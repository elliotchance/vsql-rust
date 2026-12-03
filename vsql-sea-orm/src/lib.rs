//! [SeaORM](https://www.sea-ql.org/SeaORM/) for
//! [vsql](https://github.com/elliotchance/vsql), an embedded SQL database
//! (see the [`vsql`](https://docs.rs/vsql) crate).
//!
//! [`connect`] opens a vsql database (a file, or `":memory:"`) as a SeaORM
//! [`DatabaseConnection`], and [`from_connection`] uses a
//! [`vsql::Connection`] that's already open.
//!
//! ```
//! use sea_orm::entity::prelude::*;
//! use sea_orm::{ActiveValue::Set, ConnectionTrait, TransactionTrait};
//!
//! mod cake {
//!     use sea_orm::entity::prelude::*;
//!
//!     #[derive(Clone, Debug, PartialEq, DeriveEntityModel)]
//!     #[sea_orm(table_name = "cake")]
//!     pub struct Model {
//!         #[sea_orm(primary_key, auto_increment = false)]
//!         pub id: i32,
//!         pub name: String,
//!     }
//!
//!     #[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
//!     pub enum Relation {}
//!
//!     impl ActiveModelBehavior for ActiveModel {}
//! }
//!
//! # #[tokio::main(flavor = "current_thread")]
//! # async fn main() -> Result<(), DbErr> {
//! let db = vsql_sea_orm::connect(":memory:").await?;
//! db.execute_unprepared(r#"CREATE TABLE "cake" ("id" INTEGER PRIMARY KEY, "name" VARCHAR(100))"#)
//!     .await?;
//!
//! let cake = cake::ActiveModel {
//!     id: Set(1),
//!     name: Set("Chocolate".to_string()),
//! }
//! .insert(&db)
//! .await?;
//!
//! let txn = db.begin().await?;
//! let mut cake: cake::ActiveModel = cake.into();
//! cake.name = Set("Lemon".to_string());
//! cake.update(&txn).await?;
//! txn.commit().await?;
//!
//! let cakes = cake::Entity::find()
//!     .filter(cake::Column::Name.starts_with("L"))
//!     .all(&db)
//!     .await?;
//! assert_eq!(cakes[0].name, "Lemon");
//! # Ok(())
//! # }
//! ```
//!
//! # How it works
//!
//! It's a SeaORM proxy connection ([`Database::connect_proxy`]): the
//! connection is on its own thread, which executes the statements that SeaORM
//! sends it, so the async runtime isn't blocked.
//!
//! SeaORM builds the SQL of the MySQL backend ([`DbBackend::MySql`]), since
//! vsql doesn't have `RETURNING`, which SeaORM always uses for PostgreSQL (and
//! for SQLite with SeaORM's default `sqlite-use-returning-for-3_35` feature).
//! Before it's executed, the SQL is changed to vsql's: a `` `quoted` ``
//! identifier is `"quoted"`, the parameters of `LIMIT ?` and `OFFSET ?` are
//! put in the SQL, and `VALUES ()` is `DEFAULT VALUES`. String literals are
//! left as they are, so in SQL that's written by hand they're vsql's (a `'`
//! is `''`, and `\` is just `\`).
//!
//! # Types
//!
//! SeaORM only reads a column as the Rust type of its value, so a field of a
//! model must have the type of its column (for an `Option`, a value of a
//! different type is `None`):
//!
//! | SQL                               | Rust                                   |
//! |-----------------------------------|----------------------------------------|
//! | `BOOLEAN`                         | `bool`                                 |
//! | `SMALLINT`                        | `i16`                                  |
//! | `INTEGER`                         | `i32`                                  |
//! | `BIGINT`                          | `i64`                                  |
//! | `REAL`                            | `f32`                                  |
//! | `DOUBLE PRECISION`                | `f64`                                  |
//! | `DECIMAL`, `NUMERIC`, `DECFLOAT`  | `Decimal` (`String` without the `rust_decimal` feature) |
//! | `CHARACTER`, `VARCHAR`, `CLOB`    | `String`                               |
//! | `JSON`                            | `String` (its JSON text)               |
//! | `BINARY`, `VARBINARY`, `BLOB`     | `Vec<u8>`                              |
//! | `DATE`                            | `NaiveDate` (`chrono`), `time::Date` (`time`) |
//! | `TIME`                            | `NaiveTime` (`chrono`), `time::Time` (`time`) |
//! | `TIMESTAMP`                       | `NaiveDateTime` (`chrono`), `PrimitiveDateTime` (`time`) |
//! | `TIMESTAMP WITH TIME ZONE`        | `DateTime<FixedOffset>` (`chrono`), `OffsetDateTime` (`time`) |
//! | `TIME WITH TIME ZONE`, `INTERVAL` | `String`                               |
//!
//! Dates and times are `String` without the `chrono` and `time` features, and
//! they're chrono's with both. A parameter can be any of these types (and
//! unsigned integers, `char`, chrono's `DateTime<Utc>` and `DateTime<Local>`),
//! which is cast to the type it's used as.
//!
//! `COUNT(*)` is an `INTEGER` in vsql (an `i32`), except for SeaORM's own
//! counts (`count`, and the paginator's), which are `i64`.
//!
//! A column that vsql folded to upper case (a name that isn't quoted, such as
//! `x` in `SELECT 1 AS x`) is named in lower case, since SeaORM gets columns
//! by their lower case names.
//!
//! # Transactions
//!
//! [`TransactionTrait::begin`](sea_orm::TransactionTrait::begin) and
//! [`transaction`](sea_orm::TransactionTrait::transaction) start a READ
//! COMMITTED transaction (the isolation level and access mode of
//! [`begin_with_config`](sea_orm::TransactionTrait::begin_with_config) are
//! ignored, since SeaORM doesn't give them to a proxy connection), and a
//! transaction that's started in a transaction is a savepoint.
//!
//! The connection is one vsql connection, so while it's in a transaction,
//! every statement of the [`DatabaseConnection`] (and its clones) is in the
//! transaction, not just the statements of the
//! [`DatabaseTransaction`](sea_orm::DatabaseTransaction). Use one connection
//! for each task that starts transactions (which can share a database file).
//!
//! SeaORM doesn't get the error of starting, committing or rolling back a
//! transaction from a proxy connection, so it's the error of the connection's
//! next statement instead.
//!
//! # What doesn't work
//!
//! - A primary key that the database generates (an identity column, which is
//!   `auto_increment` in SeaORM): vsql can't tell SeaORM its value, so
//!   inserting a model without its primary key inserts the row, but returns
//!   [`DbErr::RecordNotInserted`]. Set the
//!   primary key (`#[sea_orm(primary_key, auto_increment = false)]`), for
//!   example from a sequence (`SELECT NEXT VALUE FOR seq`).
//! - Whatever needs `RETURNING`, such as `exec_with_returning_many` and
//!   `exec_with_returning_keys`.
//! - The schema and migration tools (`Schema::create_table_from_entity`,
//!   sea-orm-migration, sea-orm-cli): they make MySQL's DDL. Write the
//!   `CREATE TABLE` statements for vsql.
//! - What vsql doesn't have: upserts (`ON CONFLICT`), JSON, UUID and array
//!   values, and `TIME WITH TIME ZONE` and `INTERVAL` as Rust types.
//! - `DbErr::sql_err` (such as a unique constraint violation) only knows
//!   SQLx's errors: an error from vsql is a `DbErr::Exec` or `DbErr::Query`
//!   with vsql's message and SQLSTATE.
//!
//! # Features
//!
//! - `chrono` (default): dates and times are chrono's.
//! - `time`: dates and times are time's (without `chrono`).
//! - `rust_decimal` (default): `DECIMAL`, `NUMERIC` and `DECFLOAT` are
//!   `Decimal`.

mod sql;
mod value;
mod worker;

use std::path::Path;
use std::sync::mpsc::{self, Sender};
use std::sync::Arc;

use sea_orm::{
    Database, DatabaseConnection, DbBackend, DbErr, ProxyDatabaseTrait, ProxyExecResult, ProxyRow,
    RuntimeErr, Statement,
};
use tokio::sync::oneshot;

use worker::{Command, Worker};

/// Opens a vsql database file (which is created if it doesn't exist), or an
/// in-memory database if the path is `":memory:"`, as a SeaORM connection.
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), sea_orm::DbErr> {
/// let db = vsql_sea_orm::connect(":memory:").await?;
/// # Ok(())
/// # }
/// ```
pub async fn connect<P: AsRef<Path>>(path: P) -> Result<DatabaseConnection, DbErr> {
    let path = path.as_ref().to_path_buf();
    start(move || vsql::Connection::open(path)).await
}

/// A SeaORM connection that uses a vsql connection.
///
/// ```
/// # #[tokio::main(flavor = "current_thread")]
/// # async fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let conn = vsql::Connection::open_in_memory()?;
/// conn.execute("CREATE TABLE foo (x INTEGER)", ())?;
///
/// let db = vsql_sea_orm::from_connection(conn).await?;
/// # Ok(())
/// # }
/// ```
pub async fn from_connection(conn: vsql::Connection) -> Result<DatabaseConnection, DbErr> {
    start(move || Ok(conn)).await
}

async fn start<F>(open: F) -> Result<DatabaseConnection, DbErr>
where
    F: FnOnce() -> vsql::Result<vsql::Connection> + Send + 'static,
{
    let (commands, receiver) = mpsc::channel();
    let (opened, result) = oneshot::channel();
    std::thread::spawn(move || match open() {
        Ok(conn) => {
            let _ = opened.send(Ok(()));
            Worker::new(receiver).run(conn);
        }
        Err(e) => {
            let _ = opened.send(Err(e));
        }
    });
    result
        .await
        .map_err(|_| closed())?
        .map_err(|e| DbErr::Conn(RuntimeErr::Internal(e.to_string())))?;

    let proxy: Box<dyn ProxyDatabaseTrait> = Box::new(Proxy { commands });
    Database::connect_proxy(DbBackend::MySql, Arc::new(proxy)).await
}

#[derive(Debug)]
struct Proxy {
    commands: Sender<Command>,
}

impl Proxy {
    async fn call<T>(
        &self,
        command: impl FnOnce(oneshot::Sender<T>) -> Command,
    ) -> Result<T, DbErr> {
        let (reply, result) = oneshot::channel();
        self.commands.send(command(reply)).map_err(|_| closed())?;
        result.await.map_err(|_| closed())
    }
}

#[async_trait::async_trait]
impl ProxyDatabaseTrait for Proxy {
    async fn query(&self, statement: Statement) -> Result<Vec<ProxyRow>, DbErr> {
        let (sql, params) = prepare(statement)?;
        self.call(|reply| Command::Query { sql, params, reply })
            .await?
    }

    async fn execute(&self, statement: Statement) -> Result<ProxyExecResult, DbErr> {
        let (sql, params) = prepare(statement)?;
        self.call(|reply| Command::Execute { sql, params, reply })
            .await?
    }

    async fn begin(&self) {
        let _ = self.call(Command::Begin).await;
    }

    async fn commit(&self) {
        let _ = self.call(|reply| end(true, Some(reply))).await;
    }

    async fn rollback(&self) {
        let _ = self.call(|reply| end(false, Some(reply))).await;
    }

    // When a transaction is dropped.
    fn start_rollback(&self) {
        let _ = self.commands.send(end(false, None));
    }
}

fn end(commit: bool, reply: Option<oneshot::Sender<()>>) -> Command {
    Command::End { commit, reply }
}

fn prepare(statement: Statement) -> Result<(String, Vec<vsql::Value>), DbErr> {
    let params = statement
        .values
        .map(|values| values.0)
        .unwrap_or_default()
        .into_iter()
        .map(value::to_vsql)
        .collect::<Result<_, _>>()?;

    Ok(sql::rewrite(&statement.sql, params))
}

fn closed() -> DbErr {
    DbErr::Conn(RuntimeErr::Internal(
        "the vsql connection's thread stopped".to_string(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn thread_stopped() {
        let (commands, _) = mpsc::channel();
        let proxy = Proxy { commands };
        let err = proxy
            .query(Statement::from_string(DbBackend::MySql, "SELECT 1"))
            .await
            .unwrap_err();
        assert!(matches!(err, DbErr::Conn(_)), "{err:?}");
    }

    /// The thread stops before the database is opened.
    #[tokio::test]
    async fn open_panics() {
        let err = start(|| panic!("crash")).await.unwrap_err();
        assert!(matches!(err, DbErr::Conn(_)), "{err:?}");
    }
}
