use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use futures_core::stream::BoxStream;
use futures_util::{future, stream, StreamExt, TryStreamExt};
use log::LevelFilter;
use sqlx_core::connection::{ConnectOptions, Connection, LogSettings};
use sqlx_core::executor::{Execute, Executor};
use sqlx_core::sql_str::SqlStr;
use sqlx_core::transaction::{Transaction, TransactionManager};
use sqlx_core::{Either, Error, Url};

use crate::error::{crashed, error};
use crate::row::{VsqlQueryResult, VsqlRow, VsqlStatement};
use crate::types::VsqlTypeInfo;
use crate::worker::{self, Command, Reply, Request};
use crate::Vsql;

/// The number of rows that a query sends ahead of the ones that have been
/// read.
const ROW_BUFFER: usize = 50;

/// A connection to a vsql database. It runs a [`vsql::Connection`] on a thread
/// of its own, since vsql's API is blocking, and statements run one at a time
/// in the order that they're sent.
pub struct VsqlConnection {
    requests: flume::Sender<Request>,
    /// Set when the connection's thread stops (see worker::run).
    stopped: Arc<AtomicBool>,
    depth: usize,
}

impl fmt::Debug for VsqlConnection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VsqlConnection")
            .field("depth", &self.depth)
            .finish_non_exhaustive()
    }
}

impl VsqlConnection {
    fn send(&self, command: Command) -> Result<(), Error> {
        let depth = self.depth;
        self.requests
            .send(Request { depth, command })
            .map_err(crashed)?;
        // A request that's sent while the thread is stopping could be left in
        // the channel, and never answered. The thread sets stopped before it
        // throws away the requests that are left, so a request is answered,
        // thrown away (dropping its reply), or still in the channel after the
        // thread stopped. The thread can stop after it answers (a close), so
        // stopped alone isn't a crash.
        let stuck = self.stopped.load(Ordering::SeqCst) && !self.requests.is_empty();
        (!stuck).then_some(()).ok_or(Error::WorkerCrashed)
    }

    async fn request<T>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Result<T, Error> {
        let (reply, result) = flume::bounded(1);
        self.send(command(reply))?;
        result.recv_async().await.map_err(crashed)?.map_err(error)
    }

    /// Runs a closure with the [`vsql::Connection`] on the connection's
    /// thread, and returns its result. It's in the transaction that the
    /// connection is in (if it is), and it can use any of vsql's API, such as
    /// [`execute_batch`](vsql::Connection::execute_batch) for SQL with more
    /// than one statement:
    ///
    /// ```
    /// # #[tokio::main(flavor = "current_thread")]
    /// # async fn main() -> Result<(), sqlx::Error> {
    /// use sqlx::Connection;
    ///
    /// let mut conn = vsql_sqlx::VsqlConnection::connect("vsql::memory:").await?;
    /// conn.call(|conn| {
    ///     conn.execute_batch(
    ///         "CREATE TABLE foo (x INTEGER);
    ///          INSERT INTO foo (x) VALUES (1);",
    ///     )
    /// })
    /// .await?;
    /// # Ok(())
    /// # }
    /// ```
    ///
    /// The closure shouldn't panic: the connection's thread stops, and the
    /// connection returns `sqlx::Error::WorkerCrashed` after that.
    pub async fn call<F, T>(&mut self, f: F) -> Result<T, Error>
    where
        F: FnOnce(&vsql::Connection) -> vsql::Result<T> + Send + 'static,
        T: Send + 'static,
    {
        self.request(|reply| {
            Command::Call(Box::new(move |conn| {
                let _ = reply.send(f(conn));
            }))
        })
        .await
    }
}

impl Connection for VsqlConnection {
    type Database = Vsql;
    type Options = VsqlConnectOptions;

    /// Closes the connection. A transaction that's still active is rolled
    /// back.
    fn close(self) -> impl Future<Output = Result<(), Error>> + Send + 'static {
        Box::pin(async move { self.request(Command::Close).await })
    }

    /// Drops the connection, which rolls back and closes it on its thread.
    fn close_hard(self) -> impl Future<Output = Result<(), Error>> + Send + 'static {
        drop(self);
        Box::pin(future::ok(()))
    }

    fn ping(&mut self) -> impl Future<Output = Result<(), Error>> + Send + '_ {
        Box::pin(self.call(|_| Ok(())))
    }

    fn begin(&mut self) -> impl Future<Output = Result<Transaction<'_, Vsql>, Error>> + Send + '_ {
        Transaction::begin(self, None)
    }

    fn shrink_buffers(&mut self) {}

    fn flush(&mut self) -> impl Future<Output = Result<(), Error>> + Send + '_ {
        Box::pin(future::ok(()))
    }

    fn should_flush(&self) -> bool {
        false
    }
}

/// How to connect to a vsql database: a file, or memory (the default).
///
/// As a URL, it's `vsql::memory:` for memory, or `vsql:PATH` (or
/// `vsql://PATH`) for a file, which is created if it doesn't exist. Each
/// connection to memory is a different database, so a pool of more than one
/// connection needs a file.
#[derive(Debug, Clone)]
pub struct VsqlConnectOptions {
    filename: Option<PathBuf>,
    log_settings: LogSettings,
}

impl Default for VsqlConnectOptions {
    fn default() -> Self {
        Self::new()
    }
}

impl VsqlConnectOptions {
    /// Connects to a database in memory.
    pub fn new() -> Self {
        VsqlConnectOptions {
            filename: None,
            log_settings: LogSettings::default(),
        }
    }

    /// Connects to a database file, which is created if it doesn't exist.
    pub fn filename(mut self, path: impl AsRef<Path>) -> Self {
        self.filename = Some(path.as_ref().to_path_buf());
        self
    }

    /// The database file, or None for memory.
    pub fn get_filename(&self) -> Option<&Path> {
        self.filename.as_deref()
    }
}

impl FromStr for VsqlConnectOptions {
    type Err = Error;

    fn from_str(url: &str) -> Result<Self, Error> {
        let rest = url.strip_prefix("vsql:").ok_or_else(|| {
            Error::Configuration(format!("{url:?} isn't a vsql URL (vsql:PATH)").into())
        })?;
        let options = VsqlConnectOptions::new();
        Ok(match rest.strip_prefix("//").unwrap_or(rest) {
            ":memory:" => options,
            path => options.filename(path),
        })
    }
}

impl ConnectOptions for VsqlConnectOptions {
    type Connection = VsqlConnection;

    fn from_url(url: &Url) -> Result<Self, Error> {
        url.as_str().parse()
    }

    fn to_url_lossy(&self) -> Url {
        let url = match &self.filename {
            Some(path) => format!("vsql:{}", path.display()),
            None => "vsql::memory:".to_string(),
        };
        Url::parse(&url).expect("a vsql URL")
    }

    /// Opens the database on the connection's thread.
    fn connect(&self) -> impl Future<Output = Result<VsqlConnection, Error>> + Send + '_ {
        Box::pin(async move {
            let (requests, receiver) = flume::unbounded();
            let stopped = Arc::new(AtomicBool::new(false));
            let worker_stopped = Arc::clone(&stopped);
            let (opened, result) = flume::bounded(1);
            let filename = self.filename.clone();
            let log_settings = self.log_settings.clone();
            std::thread::Builder::new()
                .name("vsql-sqlx".to_string())
                .spawn(move || {
                    let conn = match filename {
                        Some(path) => vsql::Connection::open(path),
                        None => vsql::Connection::open_in_memory(),
                    };
                    match conn {
                        Ok(conn) => {
                            let _ = opened.send(Ok(()));
                            worker::run(conn, receiver, &worker_stopped, log_settings);
                        }
                        Err(e) => {
                            let _ = opened.send(Err(e));
                        }
                    }
                })?;
            result.recv_async().await.map_err(crashed)?.map_err(error)?;

            Ok(VsqlConnection {
                requests,
                stopped,
                depth: 0,
            })
        })
    }

    fn log_statements(mut self, level: LevelFilter) -> Self {
        self.log_settings.log_statements(level);
        self
    }

    fn log_slow_statements(mut self, level: LevelFilter, duration: Duration) -> Self {
        self.log_settings.log_slow_statements(level, duration);
        self
    }
}

/// Transactions, and savepoints in them, with vsql's
/// [`Transaction`](vsql::Transaction) and [`Savepoint`](vsql::Savepoint).
pub struct VsqlTransactionManager;

impl VsqlTransactionManager {
    async fn end(conn: &mut VsqlConnection, commit: bool) -> Result<(), Error> {
        conn.request(|reply| Command::End { commit, reply }).await?;
        conn.depth -= 1;

        Ok(())
    }
}

impl TransactionManager for VsqlTransactionManager {
    type Database = Vsql;

    /// Starts a transaction (SERIALIZABLE), or a savepoint in a transaction.
    /// A statement to begin it with (`Connection::begin_with`) isn't
    /// supported, since vsql starts transactions through its API.
    fn begin<'conn>(
        conn: &'conn mut VsqlConnection,
        statement: Option<SqlStr>,
    ) -> impl Future<Output = Result<(), Error>> + Send + 'conn {
        Box::pin(async move {
            if let Some(statement) = statement {
                return Err(Error::InvalidArgument(format!(
                    "vsql can't begin a transaction with a statement: {}",
                    statement.as_str()
                )));
            }
            conn.request(Command::Begin).await?;
            conn.depth += 1;

            Ok(())
        })
    }

    fn commit(conn: &mut VsqlConnection) -> impl Future<Output = Result<(), Error>> + Send + '_ {
        Box::pin(Self::end(conn, true))
    }

    fn rollback(conn: &mut VsqlConnection) -> impl Future<Output = Result<(), Error>> + Send + '_ {
        Box::pin(Self::end(conn, false))
    }

    /// Rolls back without waiting for it (when a transaction is dropped).
    fn start_rollback(conn: &mut VsqlConnection) {
        let (reply, _) = flume::bounded(1);
        let _ = conn.send(Command::End {
            commit: false,
            reply,
        });
        conn.depth = conn.depth.saturating_sub(1);
    }

    fn get_transaction_depth(conn: &VsqlConnection) -> usize {
        conn.depth
    }
}

impl<'c> Executor<'c> for &'c mut VsqlConnection {
    type Database = Vsql;

    fn fetch_many<'e, 'q, E>(
        self,
        mut query: E,
    ) -> BoxStream<'e, Result<Either<VsqlQueryResult, VsqlRow>, Error>>
    where
        'c: 'e,
        E: Execute<'q, Vsql>,
        'q: 'e,
        E: 'q,
    {
        let args = match query.take_arguments().map_err(Error::Encode) {
            Ok(args) => args.map(|args| args.values).unwrap_or_default(),
            Err(e) => return stream::once(future::err(e)).boxed(),
        };
        let (rows, receiver) = flume::bounded(ROW_BUFFER);
        let sql = query.sql();
        if let Err(e) = self.send(Command::Execute { sql, args, rows }) {
            return stream::once(future::err(e)).boxed();
        }

        // The query ends with its result or an error. The thread stopped if
        // the rows end before that.
        stream::unfold(Some(receiver), |receiver| async move {
            let receiver = receiver?;
            Some(match receiver.recv_async().await {
                Ok(Ok(Either::Right(row))) => (Ok(Either::Right(row)), Some(receiver)),
                Ok(Ok(Either::Left(result))) => (Ok(Either::Left(result)), None),
                Ok(Err(e)) => (Err(error(e)), None),
                Err(_) => (Err(Error::WorkerCrashed), None),
            })
        })
        .boxed()
    }

    fn fetch_optional<'e, 'q, E>(self, query: E) -> BoxFuture<'e, Result<Option<VsqlRow>, Error>>
    where
        'c: 'e,
        E: Execute<'q, Vsql>,
        'q: 'e,
        E: 'q,
    {
        let rows = self.fetch_many(query).try_filter_map(|step| async move {
            Ok(match step {
                Either::Left(_) => None,
                Either::Right(row) => Some(row),
            })
        });
        Box::pin(async move { Box::pin(rows).try_next().await })
    }

    fn prepare_with<'e>(
        self,
        sql: SqlStr,
        _parameters: &'e [VsqlTypeInfo],
    ) -> BoxFuture<'e, Result<VsqlStatement, Error>>
    where
        'c: 'e,
    {
        Box::pin(async move {
            let (parameters, columns) = self
                .request(|reply| Command::Prepare {
                    sql: sql.as_str().to_string(),
                    reply,
                })
                .await?;

            Ok(VsqlStatement {
                sql,
                parameters,
                columns,
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A query that's waiting when the thread panics is WorkerCrashed.
    #[tokio::test]
    async fn crash_with_a_query_waiting() {
        let mut conn = VsqlConnection::connect("vsql::memory:").await.unwrap();
        let (go, wait) = std::sync::mpsc::channel::<()>();
        conn.send(Command::Call(Box::new(move |_| {
            let _ = wait.recv();
            panic!("crash");
        })))
        .unwrap();
        let rows = (&mut conn).fetch_many(sqlx_core::query::query("VALUES 1"));
        go.send(()).unwrap();
        let rows: Vec<_> = rows.collect().await;
        assert!(matches!(rows[..], [Err(Error::WorkerCrashed)]), "{rows:?}");

        // A query after the thread has stopped (once it's waited for) isn't
        // sent.
        std::iter::repeat_with(|| conn.requests.is_disconnected()).find(|&stopped| stopped);
        let rows: Vec<_> = (&mut conn)
            .fetch_many(sqlx_core::query::query("VALUES 1"))
            .collect()
            .await;
        assert!(matches!(rows[..], [Err(Error::WorkerCrashed)]), "{rows:?}");
    }
}
