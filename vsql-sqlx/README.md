# vsql-sqlx

An [sqlx](https://docs.rs/sqlx) driver for [vsql](https://docs.rs/vsql), a
single file or in-memory SQL database. libvsql is compiled into the crate, so
there's nothing else to install.

```toml
[dependencies]
sqlx = { version = "=0.9.1", default-features = false, features = ["derive", "runtime-tokio"] }
vsql-sqlx = "1"
```

```rust
use sqlx::{Connection, FromRow};
use vsql_sqlx::VsqlConnection;

#[derive(FromRow)]
struct Foo {
    x: i64,
    y: String,
}

let mut conn = VsqlConnection::connect("vsql::memory:").await?;
sqlx::query("CREATE TABLE foo (x INTEGER, y VARCHAR(10))")
    .execute(&mut conn)
    .await?;
sqlx::query("INSERT INTO foo (x, y) VALUES (?, ?)")
    .bind(1)
    .bind("a")
    .execute(&mut conn)
    .await?;

let foos: Vec<Foo> = sqlx::query_as("SELECT x, y FROM foo")
    .fetch_all(&mut conn)
    .await?;

let mut tx = conn.begin().await?;
sqlx::query("DELETE FROM foo").execute(&mut *tx).await?;
tx.rollback().await?;
```

The URL is `vsql::memory:` for a database in memory, or `vsql:PATH` for a
file (which is created if it doesn't exist). A pool (`vsql_sqlx::VsqlPool`)
of more than one connection needs a file, since each connection to memory is a
different database:

```rust
let pool = vsql_sqlx::VsqlPool::connect("vsql:my.vsql").await?;
sqlx::query("INSERT INTO foo (x, y) VALUES (?, ?)")
    .bind(2)
    .bind("b")
    .execute(&pool)
    .await?;
```

Each connection runs a `vsql::Connection` on a thread of its own (vsql's API
is blocking), so it works with any async runtime. `conn.call(|c| ...)` runs a
closure with that `vsql::Connection`, for anything that sqlx doesn't have,
such as `execute_batch` for SQL with more than one statement.

- A query is one statement, with `?` parameters.
- `begin()` starts a READ COMMITTED transaction, and a transaction in a
  transaction is a savepoint. `begin_with(statement)` isn't supported.
- Parameters and columns are converted in the same way as vsql's, and the
  `chrono`, `time` and `rust_decimal` features add those types (see the
  [documentation](https://docs.rs/vsql-sqlx)).
- An error from vsql is `sqlx::Error::Database`, with the SQLSTATE as its
  code.
- The compile-time checked macros (`query!`, `query_as!`) need a driver that's
  built into sqlx, so they aren't supported. Migrations aren't implemented
  yet.

## Versions

sqlx-core's traits for drivers (the ones this crate implements) aren't
covered by semver, so they can change in any sqlx release. vsql-sqlx depends
on an exact version of sqlx-core (`=0.9.1`), so your sqlx must be the same
version. vsql-sqlx needs Rust 1.94 or later.
