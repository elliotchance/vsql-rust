//! A [Diesel](https://diesel.rs) backend for
//! [vsql](https://github.com/elliotchance/vsql), an embedded SQL database
//! (see the [`vsql`] crate).
//!
//! [`VsqlConnection`] is a Diesel connection, with the [`Vsql`] backend:
//!
//! ```
//! use diesel::connection::SimpleConnection;
//! use diesel::prelude::*;
//! use vsql_diesel::VsqlConnection;
//!
//! diesel::table! {
//!     users (id) {
//!         id -> Integer,
//!         name -> Text,
//!     }
//! }
//!
//! #[derive(Queryable, Selectable, Insertable, Debug, PartialEq)]
//! #[diesel(table_name = users)]
//! #[diesel(check_for_backend(vsql_diesel::Vsql))]
//! struct User {
//!     id: i32,
//!     name: String,
//! }
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! let mut conn = VsqlConnection::establish(":memory:")?;
//! conn.batch_execute("CREATE TABLE users (id INTEGER PRIMARY KEY, name VARCHAR(100))")?;
//!
//! let alice = User { id: 1, name: "Alice".to_string() };
//! diesel::insert_into(users::table).values(&alice).execute(&mut conn)?;
//!
//! let found = users::table
//!     .filter(users::name.eq("Alice"))
//!     .select(User::as_select())
//!     .first(&mut conn)?;
//! assert_eq!(found, alice);
//! # Ok(())
//! # }
//! ```
//!
//! [`Connection::establish`](diesel::Connection::establish) opens a database
//! file (which is created if it doesn't exist), or `":memory:"` for an
//! in-memory database. Diesel is synchronous, and each statement runs on the
//! thread that uses the connection.
//!
//! # Names
//!
//! A table or column name that doesn't have an upper case letter, which is
//! how they're written in a `table!`, is upper cased in SQL (and quoted), since
//! that's the name of an identifier that isn't quoted in vsql. So `users` is
//! the table that `CREATE TABLE users (...)` creates. A name with an upper case
//! letter (such as `#[sql_name = "MyTable"]`) is quoted as it is. A column of
//! a `sql_query` is found by its name in the same way, for
//! `QueryableByName`.
//!
//! # SQL
//!
//! vsql doesn't have `RETURNING`, `ON CONFLICT` or window functions, so the
//! query builder doesn't allow them (`get_result` of an `INSERT` doesn't
//! compile, for example). `limit` and `offset` are `OFFSET n ROWS FETCH FIRST
//! n ROWS ONLY`, with the numbers in the SQL, since vsql doesn't allow a
//! parameter there. A parameter that vsql can't find the type of from where
//! it's used (such as the only expression of a `SELECT`) is an error.
//!
//! # Transactions
//!
//! [`Connection::transaction`](diesel::Connection::transaction) starts a vsql
//! transaction (READ COMMITTED), and a transaction in a transaction is a
//! savepoint, which is rolled back to if it fails.
//!
//! # Types
//!
//! | Diesel                            | SQL                                | Rust                                  |
//! |-----------------------------------|------------------------------------|---------------------------------------|
//! | `Bool`                            | `BOOLEAN`                          | `bool`                                |
//! | `SmallInt`                        | `SMALLINT`                         | `i16`                                 |
//! | `Integer`                         | `INTEGER`                          | `i32`                                 |
//! | `BigInt`                          | `BIGINT`                           | `i64`                                 |
//! | `Float`                           | `REAL`                             | `f32`                                 |
//! | `Double`                          | `DOUBLE PRECISION`                 | `f64`                                 |
//! | `Numeric` (`numeric` feature)     | `DECIMAL`, `NUMERIC`               | `bigdecimal::BigDecimal`              |
//! | `Text`                            | `CHARACTER`, `VARCHAR`, `CLOB`, `JSON` (its JSON text, as a column) | `String`, `&str` |
//! | `Binary`                          | `BINARY`, `VARBINARY`, `BLOB`      | `Vec<u8>`, `&[u8]`                    |
//! | `Date`                            | `DATE`                             | `chrono::NaiveDate`, `time::Date`     |
//! | `Time`                            | `TIME`                             | `chrono::NaiveTime`, `time::Time`     |
//! | `Timestamp`                       | `TIMESTAMP`                        | `chrono::NaiveDateTime`, `time::PrimitiveDateTime` |
//! | [`Timestamptz`](sql_types::Timestamptz) | `TIMESTAMP WITH TIME ZONE`   | [`vsql::Timestamp`], `chrono::DateTime<Utc>`, `chrono::DateTime<FixedOffset>`, `time::OffsetDateTime` |
//! | `Interval`                        | `INTERVAL`                         | `chrono::TimeDelta` (day-time)        |
//!
//! The chrono and time types need the `chrono` and `time` features. A
//! `DATE`, `TIME`, `TIMESTAMP` or `INTERVAL` column can also be read as
//! [`vsql::Date`], [`vsql::Time`], [`vsql::Timestamp`], [`vsql::Interval`]
//! or [`std::time::Duration`].
//!
//! Diesel only makes a Rust type a parameter of the query builder (such as in
//! `eq` or `values`) for the SQL types that it has those Rust types for, so
//! the vsql types and the [`Timestamptz`](sql_types::Timestamptz) types are
//! read from columns, and are parameters of a `sql_query`:
//!
//! ```
//! # use diesel::prelude::*;
//! # use diesel::connection::SimpleConnection;
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # let mut conn = vsql_diesel::VsqlConnection::establish(":memory:")?;
//! conn.batch_execute("CREATE TABLE events (happened TIMESTAMP WITH TIME ZONE)")?;
//! let happened = vsql::Timestamp {
//!     date: vsql::Date { year: 2024, month: 2, day: 29 },
//!     time: vsql::Time { hour: 13, minute: 0, second: 0, microsecond: 0, offset: Some(60) },
//! };
//! diesel::sql_query("INSERT INTO events (happened) VALUES (?)")
//!     .bind::<vsql_diesel::sql_types::Timestamptz, _>(happened)
//!     .execute(&mut conn)?;
//! # Ok(())
//! # }
//! ```
//!
//! # Features
//!
//! - `chrono`, `time`: the date and time types above.
//! - `numeric`: `BigDecimal` for `Numeric`.
//! - `r2d2`: [`VsqlConnection`] can be used with
//!   `diesel::r2d2::ConnectionManager`, for a pool of connections to a
//!   database file.

pub mod backend;
mod connection;
pub mod query_builder;
pub mod sql_types;
mod types;

pub use backend::Vsql;
pub use connection::{VsqlConnection, VsqlField, VsqlRow, VsqlTransactionManager};
