//! An [sqlx](https://docs.rs/sqlx) driver for [vsql](https://docs.rs/vsql), an
//! embedded SQL database (a file or memory) that's compiled into the crate.
//!
//! ```
//! use sqlx::{Connection, FromRow};
//! use vsql_sqlx::VsqlConnection;
//!
//! #[derive(FromRow)]
//! struct Foo {
//!     x: i64,
//!     y: String,
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), sqlx::Error> {
//! let mut conn = VsqlConnection::connect("vsql::memory:").await?;
//! sqlx::query("CREATE TABLE foo (x INTEGER, y VARCHAR(10))")
//!     .execute(&mut conn)
//!     .await?;
//! sqlx::query("INSERT INTO foo (x, y) VALUES (?, ?)")
//!     .bind(1)
//!     .bind("a")
//!     .execute(&mut conn)
//!     .await?;
//!
//! let foos: Vec<Foo> = sqlx::query_as("SELECT x, y FROM foo")
//!     .fetch_all(&mut conn)
//!     .await?;
//! assert_eq!((foos[0].x, foos[0].y.as_str()), (1, "a"));
//! # Ok(())
//! # }
//! ```
//!
//! # Connecting
//!
//! The URL is `vsql::memory:` for a database in memory, or `vsql:PATH` (or
//! `vsql://PATH`) for a database file, which is created if it doesn't exist
//! (see [`VsqlConnectOptions`]). Each connection to memory is a different
//! database, so a [`VsqlPool`] of more than one connection needs a file:
//!
//! ```no_run
//! # async fn f() -> Result<(), sqlx::Error> {
//! let pool = vsql_sqlx::VsqlPool::connect("vsql:my.vsql").await?;
//! sqlx::query("INSERT INTO foo (x) VALUES (?)").bind(1).execute(&pool).await?;
//! # Ok(())
//! # }
//! ```
//!
//! Each connection runs a [`vsql::Connection`] on a thread of its own (since
//! vsql's API is blocking), so it works with any async runtime. Its statements
//! run one at a time, in the order that they're sent.
//!
//! # Statements
//!
//! Each query is one SQL statement, with a `?` for each parameter.
//! [`VsqlConnection::call`] runs a closure with the [`vsql::Connection`], such
//! as [`execute_batch`](vsql::Connection::execute_batch) for SQL with more than
//! one statement.
//!
//! # Transactions
//!
//! `conn.begin()` starts a SERIALIZABLE transaction, and a transaction in a
//! transaction is a savepoint. A transaction can't be started with a statement
//! (`begin_with`), and `START TRANSACTION`, `COMMIT` and `ROLLBACK` can't be
//! executed as statements.
//!
//! # Types
//!
//! Parameters and columns are converted in the same way as vsql's (see
//! [`vsql::ToSql`] and [`vsql::FromSql`]):
//!
//! | SQL                              | Rust                                   |
//! |----------------------------------|----------------------------------------|
//! | `SMALLINT`, `INTEGER`, `BIGINT`  | `i8` to `i64`, `u8` to `u64` (if it's in range) |
//! | `REAL`, `DOUBLE PRECISION`       | `f32`, `f64`                           |
//! | `DECIMAL`, `NUMERIC`, `DECFLOAT` | `String`, `&str` (exact), `f64`, integers (if it's an integer in range) |
//! | `CHARACTER`, `VARCHAR`, `CLOB`   | `String`, `&str`                       |
//! | `BINARY`, `VARBINARY`, `BLOB`    | `Vec<u8>`, `&[u8]`                     |
//! | `BOOLEAN`                        | `bool`                                 |
//! | `JSON`                           | `String` (its JSON text), as a column  |
//! | `DATE`                           | [`vsql::Date`]                         |
//! | `TIME (WITH TIME ZONE)`          | [`vsql::Time`]                         |
//! | `TIMESTAMP (WITH TIME ZONE)`     | [`vsql::Timestamp`]                    |
//! | `INTERVAL ...`                   | [`vsql::Interval`], [`std::time::Duration`] (day-time) |
//!
//! A `NULL` is an `Option`, and any value is a [`vsql::Value`]. The `chrono`,
//! `time` and `rust_decimal` features add the same types as vsql's features.
//!
//! # Errors
//!
//! An error from vsql is a `sqlx::Error::Database` (a [`VsqlDatabaseError`]),
//! whose `code()` is the SQLSTATE, such as `"23505"` for a unique violation.
//!
//! # What isn't supported
//!
//! The compile-time checked macros (`query!` and `query_as!`) need a driver
//! that's built into sqlx, and migrations (`sqlx::migrate!`) aren't
//! implemented yet.
//!
//! # Versions
//!
//! sqlx-core's traits for drivers aren't covered by semver, so this crate
//! depends on an exact version of it (0.9.1), and so needs the same version of
//! sqlx (`sqlx = "=0.9.1"`).

mod connection;
mod error;
mod row;
mod types;
mod worker;

pub use connection::{VsqlConnectOptions, VsqlConnection, VsqlTransactionManager};
pub use error::VsqlDatabaseError;
pub use row::{VsqlColumn, VsqlQueryResult, VsqlRow, VsqlStatement};
pub use types::{VsqlArguments, VsqlTypeInfo, VsqlValue, VsqlValueRef};

use sqlx_core::database::Database;

/// vsql, as an sqlx database.
#[derive(Debug)]
pub struct Vsql;

impl Database for Vsql {
    type Connection = VsqlConnection;
    type TransactionManager = VsqlTransactionManager;
    type Row = VsqlRow;
    type QueryResult = VsqlQueryResult;
    type Column = VsqlColumn;
    type TypeInfo = VsqlTypeInfo;
    type Value = VsqlValue;
    type ValueRef<'r> = VsqlValueRef<'r>;
    type Arguments = VsqlArguments;
    type ArgumentBuffer = Vec<vsql::Value>;
    type Statement = VsqlStatement;

    const NAME: &'static str = "vsql";
    const URL_SCHEMES: &'static [&'static str] = &["vsql"];
}

/// A pool of vsql connections.
pub type VsqlPool = sqlx_core::pool::Pool<Vsql>;

/// The options of a [`VsqlPool`].
pub type VsqlPoolOptions = sqlx_core::pool::PoolOptions<Vsql>;

/// A vsql transaction.
pub type VsqlTransaction<'c> = sqlx_core::transaction::Transaction<'c, Vsql>;

sqlx_core::impl_into_arguments_for_arguments!(VsqlArguments);
sqlx_core::impl_column_index_for_row!(VsqlRow);
sqlx_core::impl_column_index_for_statement!(VsqlStatement);
sqlx_core::impl_acquire!(Vsql, VsqlConnection);
sqlx_core::impl_encode_for_option!(Vsql);
