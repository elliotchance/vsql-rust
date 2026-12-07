// ConnectionOptions, which libvsql reads when it connects.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use vsql::{Connection, ConnectionOptions, IsolationLevel, TransactionOptions};

/// A path for a new database file, which is removed when it's dropped.
struct TempPath(PathBuf);

impl TempPath {
    fn new() -> TempPath {
        static N: AtomicUsize = AtomicUsize::new(0);
        let path = std::env::temp_dir().join(format!(
            "vsql-rust-options-test-{}-{}.vsql",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        ));
        TempPath(path)
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let name = self.0.file_name().unwrap().to_str().unwrap().to_string();
        if let Ok(entries) = std::fs::read_dir(self.0.parent().unwrap()) {
            for entry in entries.flatten() {
                if entry.file_name().to_str().unwrap_or("").starts_with(&name) {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
    }
}

/// A file with a table t (x INTEGER).
fn database() -> TempPath {
    let path = TempPath::new();
    Connection::open(&path.0)
        .unwrap()
        .execute("CREATE TABLE t (x INTEGER)", ())
        .unwrap();
    path
}

fn options() -> ConnectionOptions {
    ConnectionOptions::default()
}

/// How long it takes another connection (with the timeout) to fail to insert
/// while a transaction (started with the options) has changed the table.
fn time_to_fail(timeout: Duration, transaction: TransactionOptions) -> Duration {
    let path = database();
    let mut conn = Connection::open(&path.0).unwrap();
    let tx = conn.transaction_with(transaction).unwrap();
    tx.execute("INSERT INTO t (x) VALUES (1)", ()).unwrap();

    let other = Connection::open_with_options(&path.0, options().lock_timeout(timeout)).unwrap();
    let start = Instant::now();
    let err = other
        .execute("INSERT INTO t (x) VALUES (2)", ())
        .unwrap_err();
    let elapsed = start.elapsed();
    assert_eq!(err.sqlstate(), Some("40001"), "{err}");

    // It works once the transaction has finished.
    tx.commit().unwrap();
    other.execute("INSERT INTO t (x) VALUES (2)", ()).unwrap();

    elapsed
}

#[test]
fn lock_timeout() {
    // The default transaction is SERIALIZABLE.
    let elapsed = time_to_fail(Duration::from_millis(100), TransactionOptions::default());
    // Windows timers are coarse, so allow it to finish a little early.
    assert!(elapsed >= Duration::from_millis(50), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

#[test]
fn zero_lock_timeout_does_not_wait() {
    let elapsed = time_to_fail(Duration::ZERO, TransactionOptions::default());
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
}

#[test]
fn create_index_timeout() {
    let path = database();
    let mut conn = Connection::open(&path.0).unwrap();
    let read_committed =
        TransactionOptions::default().isolation_level(IsolationLevel::ReadCommitted);
    let tx = conn.transaction_with(read_committed).unwrap();
    tx.execute("INSERT INTO t (x) VALUES (1)", ()).unwrap();

    let options = options().create_index_timeout(Duration::from_millis(100));
    let other = Connection::open_with_options(&path.0, options).unwrap();
    let start = Instant::now();
    let err = other.execute("CREATE INDEX i ON t (x)", ()).unwrap_err();
    let elapsed = start.elapsed();
    assert_eq!(err.sqlstate(), Some("55P03"), "{err}");
    // Windows timers are coarse, so allow it to finish a little early.
    assert!(elapsed >= Duration::from_millis(50), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(3), "{elapsed:?}");
}

/// Whether a SERIALIZABLE statement on another connection has to wait while
/// conn's transaction has changed the table.
fn blocks_others(conn: &mut Connection, path: &TempPath, transaction: TransactionOptions) -> bool {
    let tx = conn.transaction_with(transaction).unwrap();
    tx.execute("INSERT INTO t (x) VALUES (1)", ()).unwrap();
    let other =
        Connection::open_with_options(&path.0, options().lock_timeout(Duration::ZERO)).unwrap();
    let blocked = other.execute("INSERT INTO t (x) VALUES (2)", ()).is_err();
    tx.rollback().unwrap();
    blocked
}

#[test]
fn isolation_level() {
    let path = database();

    // A transaction is SERIALIZABLE, unless the connection says otherwise.
    let mut conn = Connection::open(&path.0).unwrap();
    assert!(blocks_others(
        &mut conn,
        &path,
        TransactionOptions::default()
    ));
    let read_committed = options().isolation_level(IsolationLevel::ReadCommitted);
    let mut conn = Connection::open_with_options(&path.0, read_committed).unwrap();
    assert!(!blocks_others(
        &mut conn,
        &path,
        TransactionOptions::default()
    ));

    // The transaction's own isolation level is used instead.
    let serializable = TransactionOptions::default().isolation_level(IsolationLevel::Serializable);
    assert!(blocks_others(&mut conn, &path, serializable));
}

#[test]
fn read_uncommitted() {
    let path = database();
    let options = options().isolation_level(IsolationLevel::ReadUncommitted);
    let mut conn = Connection::open_with_options(&path.0, options).unwrap();

    // Every statement is read only.
    let err = conn
        .execute("INSERT INTO t (x) VALUES (1)", ())
        .unwrap_err();
    assert_eq!(err.sqlstate(), Some("25006"), "{err}");
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM t", (), |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
    let tx = conn.transaction().unwrap();
    assert!(tx.execute("INSERT INTO t (x) VALUES (1)", ()).is_err());
}

#[test]
fn read_uncommitted_new_database() {
    // A new file and a database in memory open with it too, and are read only.
    let path = TempPath::new();
    let read_uncommitted = || options().isolation_level(IsolationLevel::ReadUncommitted);
    let file = Connection::open_with_options(&path.0, read_uncommitted()).unwrap();
    let memory = Connection::open_in_memory_with_options(read_uncommitted()).unwrap();
    for conn in [file, memory] {
        let err = conn.execute("CREATE TABLE t (x INTEGER)", ()).unwrap_err();
        assert_eq!(err.sqlstate(), Some("25006"), "{err}");
    }
}

#[test]
fn long_path() {
    // A path can be longer than 128 bytes.
    let mut path = TempPath::new();
    let name = format!("{}-{}.vsql", path.0.display(), "x".repeat(130));
    path.0 = PathBuf::from(name);
    assert!(path.0.as_os_str().len() > 128);
    let conn = Connection::open(&path.0).unwrap();
    conn.execute("CREATE TABLE t (x INTEGER)", ()).unwrap();
    drop(conn);
    let conn = Connection::open(&path.0).unwrap();
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM t", (), |r| r.get(0))
        .unwrap();
    assert_eq!(n, 0);
}

#[test]
fn storage_options() {
    let path = TempPath::new();
    let storage = options().page_size(512).cache_size(0).full_fsync(true);
    let conn = Connection::open_with_options(&path.0, storage).unwrap();
    conn.execute("CREATE TABLE t (x VARCHAR(100))", ()).unwrap();
    for i in 0..100 {
        conn.execute("INSERT INTO t (x) VALUES (?)", [format!("{i:0>100}")])
            .unwrap();
    }
    let n: i64 = conn
        .query_row("SELECT COUNT(*) FROM t", (), |r| r.get(0))
        .unwrap();
    assert_eq!(n, 100);

    let conn = Connection::open_in_memory_with_options(options().page_size(65535)).unwrap();
    conn.query_row("VALUES 1", (), |r| r.get::<_, i64>(0))
        .unwrap();
}

#[test]
fn invalid_values() {
    for options in [
        options().page_size(16),
        options().page_size(65536),
        options().page_size(u32::MAX),
    ] {
        let err = Connection::open_in_memory_with_options(options).unwrap_err();
        assert_eq!(err.sqlstate(), Some("HY024"), "{options:?}: {err}");
    }
}

#[test]
fn timeouts_are_rounded_up() {
    // A nanosecond is a millisecond (so it isn't 0, which doesn't wait), and a
    // timeout that's too long is the longest.
    for timeout in [Duration::from_nanos(1), Duration::MAX] {
        let options = options()
            .lock_timeout(timeout)
            .create_index_timeout(timeout);
        Connection::open_in_memory_with_options(options).unwrap();
    }
}

#[cfg(feature = "r2d2")]
#[test]
fn pool_options() {
    use vsql::pool::r2d2::ManageConnection;
    use vsql::pool::VsqlConnectionManager;

    let path = TempPath::new();
    let manager = VsqlConnectionManager::file(&path.0).with_options(options().page_size(16));
    let err = manager.connect().unwrap_err();
    assert_eq!(err.sqlstate(), Some("HY024"), "{err}");
}

#[cfg(feature = "async")]
#[tokio::test]
async fn async_options() {
    use vsql::AsyncConnection;

    let path = TempPath::new();
    let options = options().cache_size(10);
    let conn = AsyncConnection::open_with_options(&path.0, options)
        .await
        .unwrap();
    conn.call(|c| c.execute("CREATE TABLE t (x INTEGER)", ()))
        .await
        .unwrap();
    let err = AsyncConnection::open_in_memory_with_options(options.page_size(16))
        .await
        .unwrap_err();
    assert_eq!(err.sqlstate(), Some("HY024"), "{err}");
}
