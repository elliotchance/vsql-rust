//! An embedded SQL database: [vsql](https://github.com/elliotchance/vsql), a
//! single file or in-memory SQL database. libvsql (the vsql library) is
//! compiled into the crate (see [`vsql-sys`](https://docs.rs/vsql-sys)), so
//! there's nothing else to install.
//!
//! ```
//! use vsql::Connection;
//!
//! # fn main() -> vsql::Result<()> {
//! let conn = Connection::open_in_memory()?;
//! conn.execute("CREATE TABLE foo (x INTEGER, y VARCHAR(10))", ())?;
//! conn.execute("INSERT INTO foo (x, y) VALUES (?, ?)", (1, "a"))?;
//!
//! let mut stmt = conn.prepare("SELECT x, y FROM foo")?;
//! for row in stmt.query(())? {
//!     let row = row?;
//!     let x: i64 = row.get(0)?;
//!     let y: String = row.get("y")?;
//!     println!("{x} {y}");
//! }
//! # Ok(())
//! # }
//! ```
//!
//! Each statement is one SQL statement. Its `--` comments are removed before
//! it's given to vsql (which doesn't allow them), and `/* */` comments are
//! kept. [`Connection::execute_batch`] executes SQL with more than one
//! statement (separated by `;`), such as a schema.
//!
//! # Prepared statements
//!
//! [`Connection::prepare`] parses a statement once, so that it can be executed
//! many times. [`Connection::prepare_cached`] also keeps it after it's
//! dropped, for the next `prepare_cached` of the same SQL.
//!
//! # Transactions
//!
//! Each statement is committed when it finishes (or when the rows of a query
//! are dropped), unless it's in a [`Transaction`]. `START TRANSACTION`,
//! `COMMIT` and `ROLLBACK` can't be executed as statements.
//!
//! A [`Savepoint`] (see [`Transaction::savepoint`] and
//! [`Connection::savepoint`]) can be rolled back to without rolling back the
//! whole transaction, and savepoints can be nested.
//!
//! A transaction (or savepoint) that isn't committed is rolled back when it's
//! dropped, unless its [`DropBehavior`] is changed.
//! [`Connection::unchecked_transaction`] starts a transaction through a
//! `&Connection`.
//!
//! A statement waits for another connection's SERIALIZABLE transaction to
//! finish (5 seconds by default) before it fails with SQLSTATE `40001`. The
//! connection is opened with a different
//! [`lock_timeout`](ConnectionOptions::lock_timeout) by
//! [`Connection::open_with_options`].
//!
//! # Parameters
//!
//! Parameters are `?`, given as `()`, a tuple, an array, [`params!`] or
//! [`params_from_iter`], or `:name`, given as [`named_params!`] (a name can be
//! used more than once). Each Rust type is sent as an SQL type (see
//! [`Value`]), which is cast to the type it's used as:
//!
//! | Rust                                  | SQL                                        |
//! |---------------------------------------|--------------------------------------------|
//! | `None`                                | `NULL`                                     |
//! | `bool`                                | `BOOLEAN`                                  |
//! | `i8` to `i64`, `u8` to `u32`          | `BIGINT`                                   |
//! | `u64`, `i128`, `u128`                 | `BIGINT` (`NUMERIC` if it's out of range)  |
//! | `f32`, `f64`                          | `DOUBLE PRECISION`                         |
//! | `&str`, `String`, `char`, `Cow<str>`, `Box<str>`, `Rc<str>`, `Arc<str>` | `CHARACTER VARYING` (`CLOB` if it's longer than 10,485,760) |
//! | `&[u8]`, `Vec<u8>`, `[u8; N]`, `Cow<[u8]>` | `BINARY VARYING` (`BLOB` if it's longer than 10,485,760) |
//! | [`Date`]                              | `DATE`                                     |
//! | [`Time`]                              | `TIME(6)` (`WITH TIME ZONE` with an offset) |
//! | [`Timestamp`]                         | `TIMESTAMP(6)` (`WITH TIME ZONE` with an offset) |
//! | [`Interval`]                          | the `INTERVAL` literal                     |
//! | [`std::time::Duration`]               | `INTERVAL DAY TO SECOND`                   |
//!
//! A `DECFLOAT` is a [`Value::DecFloat`].
//!
//! A large `CLOB` or `BLOB` can be written from an `impl Read` with
//! [`ReadParam`], and read as an `impl Read` with
//! [`Statement::query_streaming`] and [`StreamingRow::reader`].
//!
//! # Columns
//!
//! | SQL                              | Rust                                 |
//! |----------------------------------|--------------------------------------|
//! | `SMALLINT`, `INTEGER`, `BIGINT`  | any integer type (if it's in range)  |
//! | `REAL`, `DOUBLE PRECISION`       | `f64`, `f32`                         |
//! | `DECIMAL`, `NUMERIC`, `DECFLOAT` | `String` (exact), `f64`, any integer type (if it's an integer in range) |
//! | `CHARACTER`, `VARCHAR`, `CLOB`   | `String`, `Box<str>`, `Rc<str>`, `Arc<str>`, `Cow<str>`, `char` (one character) |
//! | `BINARY`, `VARBINARY`, `BLOB`    | `Vec<u8>`, `[u8; N]`, `Box<[u8]>`, `Rc<[u8]>`, `Arc<[u8]>`, `Cow<[u8]>` |
//! | `BOOLEAN`                        | `bool`                               |
//! | `JSON`                           | `String` (its JSON text, such as `{"a":[1,2]}`), or the other types of a `CHARACTER` |
//! | `DATE`                           | [`Date`]                             |
//! | `TIME (WITH TIME ZONE)`          | [`Time`]                             |
//! | `TIMESTAMP (WITH TIME ZONE)`     | [`Timestamp`]                        |
//! | `INTERVAL ...`                   | [`Interval`], [`std::time::Duration`] (day-time, not negative) |
//!
//! A `NULL` is only an `Option`. Any column can be read as a [`Value`]. An
//! integer that's out of the range of a `BIGINT` (such as a large `u64`) is
//! sent as a `NUMERIC`, so it can be read back as the same type.
//!
//! A value can be borrowed without converting it with [`Row::get_ref`] and
//! [`Value`]'s accessors, such as [`Value::as_str`] and [`Value::as_bytes`].
//! A [`Value`] can be made with `From` (such as `Value::from("a")`), and
//! printed with `Display`.
//!
//! # Features
//!
//! - `async`: [`AsyncConnection`], which runs a connection on its own thread
//!   for async code.
//! - `chrono`: `NaiveDate`, `NaiveTime`, `NaiveDateTime`, `DateTime<FixedOffset>`
//!   and `DateTime<Utc>` as parameters and columns.
//! - `time`: `Date`, `Time`, `PrimitiveDateTime` and `OffsetDateTime` as
//!   parameters and columns, and `Duration` as a day-time `INTERVAL`.
//! - `rust_decimal`: `Decimal` as a parameter and a `DECIMAL`, `NUMERIC` or
//!   `DECFLOAT` column.
//! - `r2d2`, `deadpool`: a connection pool of a database file, see [`pool`].
//! - `serde`: a [`Row`] can be deserialized, such as into a struct with
//!   `#[derive(Deserialize)]` (see `from_row`).
//! - `uuid`: `Uuid` as a parameter (a `BINARY VARYING` of 16 bytes) and a
//!   binary or character string column (such as from `UUID_TO_BINARY`).
//! - `serde_json`: `serde_json::Value` as a parameter (a `CHARACTER VARYING`)
//!   and a `JSON` column or a character string column of JSON text.
//! - `bigdecimal`: `BigDecimal` as a parameter and a `DECIMAL`, `NUMERIC` or
//!   `DECFLOAT` column, for more digits than `rust_decimal` has (28).
//!
//! # Schema
//!
//! [`Connection::tables`], [`columns`](Connection::columns),
//! [`primary_key`](Connection::primary_key) and
//! [`foreign_keys`](Connection::foreign_keys) describe the tables of a schema,
//! and [`table_exists`](Connection::table_exists) checks for one.
//!
//! # Errors
//!
//! An error from vsql is [`Error::Sql`], with its SQLSTATE (see
//! [`Error::sqlstate`]), such as `"42P01"` for an undefined table, and its
//! [`Diagnostics`] (see [`Error::diagnostics`]), such as the constraint that
//! was violated.
//!
//! # Version
//!
//! [`version`] is the version of vsql that's compiled into the crate, and
//! [`build_info`] is how it was built.
//!
//! # Threads
//!
//! Each connection has its own libvsql environment, so connections can be
//! used from different threads at the same time. A [`Connection`] is `Send`
//! but not `Sync`. An `AsyncConnection` (with the `async` feature) runs a
//! connection on its own thread, and can be shared by async tasks.

#[cfg(feature = "async")]
mod async_connection;
mod cache;
mod connection;
mod error;
mod function;
mod optional;
mod params;
#[cfg(any(feature = "r2d2", feature = "deadpool"))]
pub mod pool;
mod raw;
mod read_param;
mod schema;
mod sql;
mod statement;
pub mod types;
mod version;

#[cfg(feature = "bigdecimal")]
mod with_bigdecimal;
#[cfg(feature = "chrono")]
mod with_chrono;
#[cfg(feature = "rust_decimal")]
mod with_rust_decimal;
#[cfg(feature = "serde")]
mod with_serde;
#[cfg(feature = "serde_json")]
mod with_serde_json;
#[cfg(feature = "time")]
mod with_time;
#[cfg(feature = "uuid")]
mod with_uuid;

#[cfg(feature = "async")]
pub use async_connection::AsyncConnection;
pub use connection::{
    Connection, ConnectionOptions, DropBehavior, IsolationLevel, Savepoint, Transaction,
    TransactionOptions,
};
pub use error::{Diagnostics, Error, Result};
pub use function::{Arguments, VirtualTableRows};
pub use optional::OptionalExtension;
pub use params::{params_from_iter, Params, ParamsFromIter};
pub use read_param::ReadParam;
pub use schema::{ForeignKey, ForeignKeyAction, PrimaryKey, Table, TableColumn, TableType};
pub use statement::{
    AndThenRows, CachedStatement, Column, ColumnReader, MappedRows, Row, RowIndex, Rows, Statement,
    StreamingRow, StreamingRows,
};
pub use types::{Date, FromSql, Interval, IntervalFields, Time, Timestamp, ToSql, Type, Value};
pub use version::{build_info, version, version_number, BuildInfo};
#[cfg(feature = "serde")]
pub use with_serde::from_row;
