// The thread that each connection runs on, since vsql's API is blocking (and
// a vsql::Connection is Send but not Sync). The async side sends it requests
// on a channel, which it runs one at a time, in order.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use flume::{Receiver, Sender};
use sqlx_core::connection::LogSettings;
use sqlx_core::logger::QueryLogger;
use sqlx_core::sql_str::SqlStr;
use sqlx_core::Either;
use vsql::{params_from_iter, Connection, Savepoint, Statement, Transaction, Value};

use crate::row::{VsqlColumn, VsqlQueryResult, VsqlRow};
use crate::types::VsqlTypeInfo;

/// Where the worker sends the result of a request.
pub(crate) type Reply<T> = Sender<vsql::Result<T>>;

/// Where the worker sends the rows of a query, and then its result.
pub(crate) type RowSender = Sender<vsql::Result<Either<VsqlQueryResult, VsqlRow>>>;

/// A command, and the transaction depth that the connection was at when it
/// was sent.
pub(crate) struct Request {
    pub(crate) depth: usize,
    pub(crate) command: Command,
}

pub(crate) enum Command {
    Execute {
        sql: SqlStr,
        args: Vec<Value>,
        rows: RowSender,
    },
    Prepare {
        sql: String,
        reply: Reply<(usize, Arc<Vec<VsqlColumn>>)>,
    },
    /// Runs a closure, which sends its own reply.
    Call(Box<dyn FnOnce(&Connection) + Send>),
    /// Starts a transaction, or a savepoint in one.
    Begin(Reply<()>),
    /// Commits (or rolls back) the transaction (or savepoint) at the request's
    /// depth, unless it has already ended.
    End {
        commit: bool,
        reply: Reply<()>,
    },
    Close(Reply<()>),
}

/// A transaction, or a savepoint in one.
enum Tx<'c> {
    Transaction(Transaction<'c>),
    Savepoint(Savepoint<'c>),
}

impl Tx<'_> {
    fn savepoint(&mut self) -> vsql::Result<Tx<'_>> {
        match self {
            Tx::Transaction(tx) => tx.savepoint(),
            Tx::Savepoint(sp) => sp.savepoint(),
        }
        .map(Tx::Savepoint)
    }

    fn end(self, commit: bool) -> vsql::Result<()> {
        match (self, commit) {
            (Tx::Transaction(tx), true) => tx.commit(),
            (Tx::Transaction(tx), false) => tx.rollback(),
            (Tx::Savepoint(sp), true) => sp.commit(),
            // Rolls back to the savepoint, and releases it.
            (Tx::Savepoint(sp), false) => sp.finish(),
        }
    }
}

/// How a transaction level stopped.
enum Next {
    /// It was committed or rolled back.
    Ended,
    /// A request for a lower depth, which the level below handles.
    Request(Request),
    /// The connection is closing (with the reply for close), or every sender
    /// was dropped.
    Exit(Option<Reply<()>>),
}

struct Worker<'c> {
    conn: &'c Connection,
    requests: Receiver<Request>,
    log_settings: LogSettings,
}

/// Sets stopped and throws away the requests that are left (dropping their
/// replies) when the thread stops, even if it panics.
struct Stop<'a> {
    requests: Receiver<Request>,
    stopped: &'a AtomicBool,
}

impl Drop for Stop<'_> {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::SeqCst);
        self.requests.drain().for_each(drop);
    }
}

/// Runs the requests until the connection is closed or dropped. A transaction
/// that's still active is rolled back.
pub(crate) fn run(
    conn: Connection,
    requests: Receiver<Request>,
    stopped: &AtomicBool,
    log_settings: LogSettings,
) {
    // Dropped when the thread stops, or panics.
    let _stop = Stop {
        requests: requests.clone(),
        stopped,
    };
    let worker = Worker {
        conn: &conn,
        requests,
        log_settings,
    };
    let next = worker.serve(None, 0);
    drop(worker);
    if let Next::Exit(Some(reply)) = next {
        let _ = reply.send(conn.close());
    }
}

impl Worker<'_> {
    /// Runs requests at a transaction depth (0 is outside of a transaction)
    /// until the transaction ends.
    ///
    /// A request for a lower depth ends this level (rolling it back), which
    /// is a transaction that the async side doesn't know about, because the
    /// future that began it was dropped before it finished.
    fn serve(&self, mut tx: Option<Tx<'_>>, depth: usize) -> Next {
        let mut pending = None;
        loop {
            let request = match pending.take() {
                Some(request) => request,
                None => match self.requests.recv() {
                    Ok(request) => request,
                    Err(_) => return Next::Exit(None),
                },
            };
            if request.depth < depth {
                return Next::Request(request);
            }

            match request.command {
                Command::Execute { sql, args, rows } => {
                    if let Err(e) = self.execute(sql, args, &rows) {
                        let _ = rows.send(Err(e));
                    }
                }
                Command::Prepare { sql, reply } => {
                    let _ = reply.send(self.prepare(&sql));
                }
                Command::Call(f) => f(self.conn),
                Command::Begin(reply) => {
                    let started = match &mut tx {
                        Some(tx) => tx.savepoint(),
                        None => self.conn.unchecked_transaction().map(Tx::Transaction),
                    };
                    match started {
                        Ok(inner) => {
                            let _ = reply.send(Ok(()));
                            match self.serve(Some(inner), depth + 1) {
                                Next::Ended => {}
                                Next::Request(request) => pending = Some(request),
                                exit => return exit,
                            }
                        }
                        Err(e) => {
                            let _ = reply.send(Err(e));
                        }
                    }
                }
                Command::End { commit, reply } if request.depth == depth && depth > 0 => {
                    let tx = tx.take().expect("a transaction at depth > 0");
                    let _ = reply.send(tx.end(commit));
                    return Next::Ended;
                }
                // The transaction already ended, because its commit or
                // rollback failed (sqlx then rolls it back), or the future
                // that ended it was dropped.
                Command::End { reply, .. } => {
                    let _ = reply.send(Ok(()));
                }
                Command::Close(reply) => return Next::Exit(Some(reply)),
            }
        }
    }

    fn prepare(&self, sql: &str) -> vsql::Result<(usize, Arc<Vec<VsqlColumn>>)> {
        let stmt = self.conn.prepare(sql)?;
        Ok((stmt.parameter_count(), columns(&stmt)))
    }

    /// Sends each row of a query, and then the result.
    fn execute(&self, sql: SqlStr, args: Vec<Value>, rows: &RowSender) -> vsql::Result<()> {
        let mut logger = QueryLogger::new(sql.clone(), self.log_settings.clone());
        let mut stmt = self.conn.prepare(sql.as_str())?;
        let rows_affected = if stmt.column_count() == 0 {
            stmt.execute(params_from_iter(args))? as u64
        } else {
            let columns = columns(&stmt);
            for row in stmt.query(params_from_iter(args))? {
                let row = VsqlRow::new(row?.into_values(), Arc::clone(&columns));
                logger.increment_rows_returned();
                if rows.send(Ok(Either::Right(row))).is_err() {
                    // The rows were dropped.
                    return Ok(());
                }
            }
            0
        };
        logger.increase_rows_affected(rows_affected);
        let _ = rows.send(Ok(Either::Left(VsqlQueryResult { rows_affected })));

        Ok(())
    }
}

fn columns(stmt: &Statement<'_>) -> Arc<Vec<VsqlColumn>> {
    Arc::new(
        stmt.columns()
            .iter()
            .enumerate()
            .map(|(ordinal, column)| VsqlColumn {
                name: column.name().to_string(),
                ordinal,
                type_info: VsqlTypeInfo(Some(column.ty())),
                nullable: column.is_nullable(),
            })
            .collect(),
    )
}
