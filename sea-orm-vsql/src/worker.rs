// The thread that owns the vsql connection and executes its statements.

use std::collections::BTreeMap;
use std::ops::Deref;
use std::sync::mpsc::Receiver;

use sea_orm::{DbErr, ProxyExecResult, ProxyRow, RuntimeErr};
use tokio::sync::oneshot;
use vsql::{params_from_iter, Connection, Savepoint, Transaction, Value};

use crate::value::to_sea;

pub(crate) enum Command {
    Query {
        sql: String,
        params: Vec<Value>,
        reply: oneshot::Sender<Result<Vec<ProxyRow>, DbErr>>,
    },
    Execute {
        sql: String,
        params: Vec<Value>,
        reply: oneshot::Sender<Result<ProxyExecResult, DbErr>>,
    },
    /// Starts a transaction, or a savepoint in the transaction.
    Begin(oneshot::Sender<()>),
    /// Commits or rolls back the innermost transaction or savepoint.
    End {
        commit: bool,
        reply: Option<oneshot::Sender<()>>,
    },
}

pub(crate) struct Worker {
    commands: Receiver<Command>,
    // SeaORM can't be given the error of starting or ending a transaction, so
    // it's the error of the next statement.
    error: Option<DbErr>,
}

impl Worker {
    pub(crate) fn new(commands: Receiver<Command>) -> Worker {
        Worker {
            commands,
            error: None,
        }
    }

    /// Executes the commands until the connection is dropped.
    pub(crate) fn run(mut self, mut conn: Connection) {
        while !self.serve(Root(&mut conn)) {}
    }

    /// Executes the commands in the scope until it ends, and returns whether
    /// the connection was dropped.
    fn serve<S: Scope>(&mut self, mut scope: S) -> bool {
        loop {
            let Ok(command) = self.commands.recv() else {
                return true;
            };
            match command {
                Command::Query { sql, params, reply } => {
                    let result = self.check().and_then(|()| query(&scope, &sql, params));
                    let _ = reply.send(result);
                }
                Command::Execute { sql, params, reply } => {
                    let result = self.check().and_then(|()| execute(&scope, &sql, params));
                    let _ = reply.send(result);
                }
                Command::Begin(reply) => {
                    let _ = reply.send(());
                    if self
                        .ok(scope.begin())
                        .is_some_and(|inner| self.serve(inner))
                    {
                        return true;
                    }
                }
                Command::End { commit, reply } => {
                    self.ok(scope.end(commit));
                    reply.map(|reply| reply.send(()));
                    return false;
                }
            }
        }
    }

    fn check(&mut self) -> Result<(), DbErr> {
        self.error.take().map_or(Ok(()), Err)
    }

    fn ok<T>(&mut self, result: vsql::Result<T>) -> Option<T> {
        result.map_err(|e| self.error = Some(exec_err(e))).ok()
    }
}

/// The connection, a transaction or a savepoint.
trait Scope: Deref<Target = Connection> {
    type Inner<'a>: Scope
    where
        Self: 'a;

    fn begin(&mut self) -> vsql::Result<Self::Inner<'_>>;

    fn end(self, commit: bool) -> vsql::Result<()>;
}

struct Root<'a>(&'a mut Connection);

impl Deref for Root<'_> {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        self.0
    }
}

impl Scope for Root<'_> {
    type Inner<'a>
        = Transaction<'a>
    where
        Self: 'a;

    fn begin(&mut self) -> vsql::Result<Transaction<'_>> {
        self.0.transaction()
    }

    // There's no transaction to end.
    fn end(self, _: bool) -> vsql::Result<()> {
        Ok(())
    }
}

impl Scope for Transaction<'_> {
    type Inner<'a>
        = Savepoint<'a>
    where
        Self: 'a;

    fn begin(&mut self) -> vsql::Result<Savepoint<'_>> {
        self.savepoint()
    }

    fn end(self, commit: bool) -> vsql::Result<()> {
        if commit {
            self.commit()
        } else {
            self.rollback()
        }
    }
}

impl Scope for Savepoint<'_> {
    type Inner<'a>
        = Savepoint<'a>
    where
        Self: 'a;

    fn begin(&mut self) -> vsql::Result<Savepoint<'_>> {
        self.savepoint()
    }

    // Rolling back a savepoint (which it does when it's finished, by default)
    // keeps it, so it's then released.
    fn end(self, commit: bool) -> vsql::Result<()> {
        if commit {
            self.commit()
        } else {
            self.finish()
        }
    }
}

fn query(conn: &Connection, sql: &str, params: Vec<Value>) -> Result<Vec<ProxyRow>, DbErr> {
    let mut stmt = conn.prepare(sql).map_err(query_err)?;
    let columns: Vec<_> = stmt
        .columns()
        .iter()
        .map(|c| {
            let name = column_name(c.name());
            // SeaORM's count (and paginator) reads its COUNT(*), which is an
            // INTEGER in vsql, as an i64.
            let ty = match c.ty() {
                vsql::Type::Integer if name == "num_items" => vsql::Type::BigInt,
                ty => ty,
            };
            (name, ty)
        })
        .collect();

    let mut rows = Vec::new();
    for row in stmt.query(params_from_iter(params)).map_err(query_err)? {
        let mut values = BTreeMap::new();
        for ((name, ty), value) in columns.iter().zip(row.map_err(query_err)?.into_values()) {
            values.insert(name.clone(), to_sea(*ty, value)?);
        }
        rows.push(ProxyRow::new(values));
    }

    Ok(rows)
}

fn execute(conn: &Connection, sql: &str, params: Vec<Value>) -> Result<ProxyExecResult, DbErr> {
    let rows = conn
        .execute(sql, params_from_iter(params))
        .map_err(exec_err)?;

    // vsql can't tell the value an identity column was given.
    Ok(ProxyExecResult::new(0, rows as u64))
}

/// vsql folds a name that isn't quoted (such as `num_items` in SeaORM's
/// `COUNT(*) AS num_items`) to upper case, and SeaORM gets its columns by
/// their lower case names.
fn column_name(name: &str) -> String {
    if name.chars().any(char::is_lowercase) {
        name.to_string()
    } else {
        name.to_lowercase()
    }
}

fn query_err(e: vsql::Error) -> DbErr {
    DbErr::Query(RuntimeErr::Internal(e.to_string()))
}

fn exec_err(e: vsql::Error) -> DbErr {
    DbErr::Exec(RuntimeErr::Internal(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // SeaORM doesn't end a transaction that it hasn't started, but if it did,
    // the connection would keep working.
    #[test]
    fn end_without_transaction() {
        let (commands, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            Worker::new(receiver).run(Connection::open_in_memory().unwrap())
        });

        let (reply, ended) = oneshot::channel();
        commands
            .send(Command::End {
                commit: true,
                reply: Some(reply),
            })
            .unwrap();
        ended.blocking_recv().unwrap();

        let (reply, result) = oneshot::channel();
        commands
            .send(Command::Execute {
                sql: "CREATE TABLE foo (x INTEGER)".to_string(),
                params: Vec::new(),
                reply,
            })
            .unwrap();
        assert_eq!(result.blocking_recv().unwrap().unwrap().rows_affected, 0);

        drop(commands);
        worker.join().unwrap();
    }

    // The connection is dropped in a transaction.
    #[test]
    fn closed_in_transaction() {
        let (commands, receiver) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            Worker::new(receiver).run(Connection::open_in_memory().unwrap())
        });

        let (reply, begun) = oneshot::channel();
        commands.send(Command::Begin(reply)).unwrap();
        begun.blocking_recv().unwrap();

        drop(commands);
        worker.join().unwrap();
    }
}
