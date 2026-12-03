# vsql-rust

A Rust crate for [vsql](https://github.com/elliotchance/vsql), a single file or
in-memory SQL database. libvsql (the vsql library) is compiled into the crate,
so there's nothing else to install.

```toml
[dependencies]
vsql = "1"
```

```rust
use vsql::Connection;

fn main() -> vsql::Result<()> {
    let conn = Connection::open("test.vsql")?;
    conn.execute("CREATE TABLE foo (x INTEGER, y VARCHAR(10))", ())?;
    conn.execute("INSERT INTO foo (x, y) VALUES (?, ?)", (1, "a"))?;

    let mut stmt = conn.prepare("SELECT x, y FROM foo")?;
    for row in stmt.query(())? {
        let row = row?;
        let x: i64 = row.get(0)?;
        let y: String = row.get("y")?;
        println!("{x} {y}");
    }

    Ok(())
}
```

`Connection::open` creates the file if it doesn't exist, and
`Connection::open_in_memory` is a database that only exists for the life of
the connection. The API follows [rusqlite](https://docs.rs/rusqlite).
`execute` and `prepare` take one statement, and `execute_batch` executes SQL
with more than one statement (separated by `;`), such as a schema.

See the [documentation](https://docs.rs/vsql) for parameters, transactions and
the Rust type of each column type, and
[vsql/examples/main.rs](vsql/examples/main.rs) for a complete program:

```sh
cargo run --example main
```

## Prepared statements

`conn.prepare` parses a statement once, so it can be executed many times.
`conn.prepare_cached` also keeps it (in a cache of the 16 most recently used
statements) when it's dropped, for the next `prepare_cached` of the same SQL:

```rust
for x in 1..=3 {
    conn.prepare_cached("INSERT INTO foo (x) VALUES (?)")?.execute([x])?;
}
```

## Transactions

Each statement is committed when it finishes (or when the rows of a query are
dropped), unless it's in a transaction:

```rust
let tx = conn.transaction()?;
tx.execute("INSERT INTO foo (x) VALUES (?)", [2])?;
tx.commit()?; // Or it's rolled back when it's dropped.
```

Transactions are `SERIALIZABLE` (or the connection's isolation level, see
[Connection options](#connection-options)) unless another isolation level (or
a read only transaction) is given with `transaction_with`. vsql's transactions are
`READ COMMITTED` or `SERIALIZABLE`: `READ UNCOMMITTED` is `READ COMMITTED` (and
read only), and `REPEATABLE READ` is `SERIALIZABLE`.

A savepoint can be rolled back to without rolling back the whole transaction:

```rust
let mut tx = conn.transaction()?;
tx.execute("INSERT INTO foo (x) VALUES (?)", [3])?;
{
    let mut sp = tx.savepoint()?;
    sp.execute("INSERT INTO foo (x) VALUES (?)", [4])?;
    sp.rollback()?; // Undoes 4, the savepoint is still active.
    sp.execute("INSERT INTO foo (x) VALUES (?)", [5])?;
    sp.commit()?; // Or it's rolled back to (and released) when it's dropped.
}
tx.commit()?; // 3 and 5.
```

Savepoints can be nested (`sp.savepoint()`), and `conn.savepoint()` starts a
transaction with a savepoint, which is committed when the savepoint is.

`tx.set_drop_behavior(vsql::DropBehavior::Commit)` commits a transaction (or
savepoint) when it's dropped instead (or `Ignore` or `Panic`), and
`tx.finish()` ends it that way and returns the error that dropping it
ignores. `conn.unchecked_transaction()` starts a transaction through a
`&Connection` (such as one in an `Rc`), which is an error if the connection is
already in a transaction.

## Parameters

Parameters are `?`, or `:name` with `named_params!` (a name can be used more
than once):

```rust
conn.execute(
    "UPDATE foo SET y = :y WHERE x = :x OR x = :x + 1",
    vsql::named_params! { ":x": 1, ":y": "b" },
)?;
```

## Custom functions

A Rust closure can be the body of an SQL function, until the connection is
closed. It's registered with a `CREATE FUNCTION` whose body is `EXTERNAL`
(with `LANGUAGE C` and `NO SQL`). The arguments are converted to the types of
the parameters, and the result is cast to the return type (`None` is NULL):

```rust
// no_pennies rounds an amount to 0.05. It's NULL for NULL, and a negative
// amount is an error.
conn.create_function(
    "CREATE FUNCTION no_pennies(amount DOUBLE PRECISION) \
     RETURNS DOUBLE PRECISION LANGUAGE C NO SQL EXTERNAL",
    |args| {
        let Some(amount) = args.get::<Option<f64>>(0)? else {
            return Ok(None);
        };
        if amount < 0.0 {
            return Err(vsql::Error::sql("22003", "amount is negative"));
        }
        Ok(Some((amount / 0.05).round() * 0.05))
    },
)?;

let mut stmt = conn.prepare("SELECT product_name, no_pennies(price) AS total FROM products")?;
```

- **Errors:** an `Error::sql` keeps its SQLSTATE. Any other error, or a panic,
  is `38000` (external routine exception).
- **The connection:** the closure runs while the statement runs, so it can't
  use the connection.
- **Arguments:** a `?` argument needs a CAST, and argument types aren't widened
  to find a function (an `INTEGER` doesn't match a `SMALLINT` parameter).
- **NULLs:** the closure is called even when an argument is NULL, unless the
  function is `RETURNS NULL ON NULL INPUT`.
- **Types:** parameters and results can be any of the types below, including
  an `INTERVAL` with its qualifier and precisions (a `vsql::Interval`, or a
  `Duration` for a day-time interval). A `CLOB` parameter takes a character
  string and a `BLOB` a binary string. A result that's NaN or infinite is an
  error (`22003`), like a parameter.

```rust
// next_month adds a month to a year-month interval.
conn.create_function(
    "CREATE FUNCTION next_month(i INTERVAL YEAR(3) TO MONTH) \
     RETURNS INTERVAL YEAR(3) TO MONTH LANGUAGE C NO SQL EXTERNAL",
    |args| {
        let mut i: vsql::Interval = args.get(0)?;
        i.months += 1;
        Ok(i)
    },
)?;

let i: vsql::Interval = conn.query_row("VALUES next_month(INTERVAL '1-11' YEAR TO MONTH)", (), |r| r.get(0))?;
println!("{i}"); // INTERVAL '2-00' YEAR(2) TO MONTH
```

## Virtual tables

A virtual table's rows come from a Rust closure, which is called each time the
table is read. It's registered with a `CREATE VIRTUAL TABLE`, which only has
the name and type of each column:

```rust
conn.create_virtual_table(
    "CREATE VIRTUAL TABLE produce (name VARCHAR(50), price NUMERIC(5, 2), organic BOOLEAN, picked DATE)",
    |rows| {
        rows.add_row(vsql::params!["Apple", "0.42", true, "2026-11-20"])?;
        rows.add_row(vsql::params!["Banana", "0.28", false, "2026-11-25"])?;
        rows.add_row(vsql::params!["Avocado", "1.67", true, None::<&str>])
    },
)?;

let mut stmt = conn.prepare("SELECT name, price, picked FROM produce WHERE organic ORDER BY price")?;
// Apple 0.42 2026-11-20
// Avocado 1.67 NULL
```

Each value is cast to the type of its column. A price is a string, since a
`NUMERIC` keeps a fixed number of decimal places.

## Connection options

vsql only reads its connection options when it connects, so they're set by
opening the connection with `ConnectionOptions`. An option that isn't set is
vsql's default:

```rust
use std::time::Duration;
use vsql::{Connection, ConnectionOptions};

let options = ConnectionOptions::default()
    .lock_timeout(Duration::from_millis(100))
    .cache_size(10_000);
let conn = Connection::open_with_options("my.vsql", options)?;
```

| Option                 | Sets                                                                                                   | Default        |
| ---------------------- | ------------------------------------------------------------------------------------------------------ | -------------- |
| `lock_timeout`         | how long a `SERIALIZABLE` statement or transaction waits for another connection before `40001` (0 doesn't wait) | 5s             |
| `create_index_timeout` | how long `CREATE INDEX` waits for the transactions that changed the table before `55P03`              | 60s            |
| `isolation_level`      | the isolation level of statements outside of a transaction, and of `transaction()`                     | `SERIALIZABLE` |
| `cache_size`           | pages of the file kept in memory (0 for none)                                                          | 2000           |
| `page_size`            | octets in a page (17 to 65535) of a new file or a database in memory                                   | 4096           |
| `full_fsync`           | `F_FULLFSYNC` on macOS                                                                                 | off            |

A value that vsql doesn't accept is an error (SQLSTATE `HY024`) when the
connection is opened. A pool's connections are opened with
`VsqlConnectionManager::file("my.vsql").with_options(options)`, and an
`AsyncConnection` with `AsyncConnection::open_with_options`.

## Types

| SQL                              | Rust                                           |
|----------------------------------|------------------------------------------------|
| `SMALLINT`, `INTEGER`, `BIGINT`  | any integer type (if it's in range)            |
| `REAL`, `DOUBLE PRECISION`       | `f64`, `f32`                                   |
| `DECIMAL`, `NUMERIC`, `DECFLOAT` | `String` (exact), `f64`, `rust_decimal::Decimal`, `bigdecimal::BigDecimal`, any integer type (if it's an integer in range) |
| `CHARACTER`, `VARCHAR`, `CLOB`   | `String`, `Box<str>`, `Rc<str>`, `Arc<str>`, `Cow<str>`, `char` (one character), `serde_json::Value` (JSON text), `uuid::Uuid` (its string, as a column) |
| `BINARY`, `VARBINARY`, `BLOB`    | `Vec<u8>`, `[u8; N]`, `Box<[u8]>`, `Rc<[u8]>`, `Arc<[u8]>`, `Cow<[u8]>` (`&[u8]` as a parameter), `uuid::Uuid` (16 bytes) |
| `BOOLEAN`                        | `bool`                                         |
| `JSON`                           | `String` (its JSON text, such as `{"a":[1,2]}`), `serde_json::Value`, as a column |
| `DATE`                           | `vsql::Date`, `chrono::NaiveDate`, `time::Date` |
| `TIME`                           | `vsql::Time`, `chrono::NaiveTime`, `time::Time` |
| `TIMESTAMP`                      | `vsql::Timestamp`, `chrono::NaiveDateTime`, `time::PrimitiveDateTime` |
| `TIMESTAMP WITH TIME ZONE`       | `vsql::Timestamp`, `chrono::DateTime<FixedOffset>`, `chrono::DateTime<Utc>`, `time::OffsetDateTime` |
| `INTERVAL ...`                   | `vsql::Interval`, `time::Duration` (day-time)  |

A `JSON` column is read as its JSON text (a `vsql::Value::Text`), and the JSON
`null` is the string `"null"`. A string can't be stored in a `JSON` column, so
it's parsed with `JSON` in SQL, such as `INSERT INTO t (j) VALUES (JSON(?))`.

A `DECFLOAT` is a `vsql::Value::DecFloat` (a string such as `"1.5E+20"`) as a
parameter. A `vsql::Interval` is a number of months (`YEAR`, `MONTH` or
`YEAR TO MONTH`) or microseconds (the other fields):

```rust
let i: vsql::Interval = conn.query_row("VALUES INTERVAL '1 2' DAY TO HOUR", (), |r| r.get(0))?;
assert_eq!(i.microseconds, 26 * 3600 * 1_000_000);
println!("{i}"); // INTERVAL '1 02' DAY(2) TO HOUR
```

A day-time interval is also a `std::time::Duration` (if it isn't negative) or
a `chrono::Duration`, and a year-month interval is a `chrono::Months`. As a
parameter, these are a `DAY TO SECOND` or `YEAR TO MONTH` interval, which is
cast to the type it's used as:

```rust
let d = std::time::Duration::from_secs(5400);
let i: vsql::Interval = conn.query_row("VALUES CAST(? AS INTERVAL HOUR TO MINUTE)", [d], |r| r.get(0))?;
println!("{i}"); // INTERVAL '1:30' HOUR(2) TO MINUTE
```

A `NULL` is an `Option`, and any value can be read as a `vsql::Value`, or
borrowed without a copy:

```rust
let name: Option<&str> = row.get_ref("name")?.as_str();
```

The `chrono`, `time` and `rust_decimal` types need those features:

```toml
vsql = { version = "1", features = ["chrono", "time", "rust_decimal"] }
```

The `uuid`, `serde_json` and `bigdecimal` features are the same. vsql's
`UUID_TO_BINARY` and `BINARY_TO_UUID` functions convert a `uuid::Uuid`
between its 16 bytes and its string.

### Large objects

A large `CLOB` or `BLOB` can be written from an `impl Read` (such as a file)
and read as an `impl Read`, in pieces, so it's never all in memory in Rust
(vsql itself still holds the whole value):

```rust
let file = std::fs::File::open("photo.jpg")?;
conn.execute("INSERT INTO photos (id, data) VALUES (?, ?)", vsql::params![1, vsql::ReadParam::binary(file)])?;

let mut stmt = conn.prepare("SELECT id, data FROM photos")?;
let mut rows = stmt.query_streaming(())?;
while let Some(mut row) = rows.next()? {
    let id: i64 = row.get(0)?;
    if let Some(mut data) = row.reader(1)? {
        std::io::copy(&mut data, &mut std::fs::File::create(format!("{id}.jpg"))?)?;
    }
}
```

## Schema

The tables, columns and keys of a schema (`None` is the current schema), with
names as they're stored (upper case unless they were quoted):

```rust
for table in conn.tables(None)? {
    for column in conn.columns(None, &table.name)? {
        println!("{}.{} {:?}", table.name, column.name, column.ty);
    }
}
assert!(conn.table_exists(None, "FOO")?);
let pk = conn.primary_key(None, "FOO")?; // Option<PrimaryKey>
let fks = conn.foreign_keys(None, "FOO")?; // Vec<ForeignKey>
```

## Structs

With the `serde` feature, a row can be deserialized into a struct (or a tuple
or map). Fields are matched to columns by name, ignoring case:

```toml
vsql = { version = "1", features = ["serde"] }
```

```rust
#[derive(serde::Deserialize)]
struct Foo {
    x: i64,
    y: Option<String>,
}

let mut stmt = conn.prepare("SELECT x, y FROM foo")?;
let foos = stmt
    .query_map((), |row| vsql::from_row::<Foo>(row))?
    .collect::<vsql::Result<Vec<_>>>()?;
```

## Errors

An error from vsql is `vsql::Error::Sql`, with its SQLSTATE:

```rust
match conn.execute("DELETE FROM nope", ()) {
    Err(e) if e.sqlstate() == Some("42P01") => println!("no such table"),
    other => other?,
};
```

`e.diagnostics()` has the constraint, table or column that the error is about:

```rust
if let Err(e) = conn.execute("INSERT INTO foo (id) VALUES (1)", ()) {
    if let Some(name) = e.diagnostics().and_then(|d| d.constraint_name.as_deref()) {
        println!("violates {name}");
    }
}
```

## Connection pools

The `r2d2` and `deadpool` features have `vsql::pool::VsqlConnectionManager`,
which opens connections to a database file for a pool (an in-memory database
can't be pooled, since each connection to memory is a different database):

```rust
let pool = r2d2::Pool::new(vsql::pool::VsqlConnectionManager::file("my.vsql"))?;
let conn = pool.get()?;
conn.execute("INSERT INTO foo (x) VALUES (1)", ())?;
```

## Version

`vsql::version()` is the version of vsql that's compiled into the crate (such
as `"1.7.58"`), and `vsql::build_info()` has how it was built.

## Threads

Each connection has its own libvsql environment, so different connections can
be used from different threads at the same time. A `Connection` can be moved
to another thread (it's `Send`), but not shared (it isn't `Sync`).

For async code, the `async` feature has `vsql::AsyncConnection`, which runs a
connection on its own thread (with any async runtime). It can be cloned and
shared by tasks, and each `call` runs a closure with the connection:

```rust
let conn = vsql::AsyncConnection::open("my.vsql").await?;
let n: i64 = conn
    .call(|conn| conn.query_row("SELECT COUNT(*) FROM foo", (), |r| r.get(0)))
    .await?;
```

## Crates

- [`vsql`](vsql): the API.
- [`vsql-sys`](vsql-sys): the raw libvsql bindings, which compile libvsql from
  the amalgamation.
- [`vsql-sqlx`](vsql-sqlx): an [sqlx](https://docs.rs/sqlx) driver.
- [`vsql-diesel`](vsql-diesel): a [Diesel](https://diesel.rs) backend
  (Rust 1.88 or later).
- [`vsql-sea-orm`](vsql-sea-orm): [SeaORM](https://www.sea-ql.org/SeaORM/)
  for vsql (`vsql_sea_orm::connect("my.vsql").await?` is a
  `DatabaseConnection`), which needs Rust 1.94. See its docs for what works.

## Requirements

macOS, Linux (glibc or musl) and Windows (MSVC, and GNU on x86-64) are
supported, on ARM64 and x86-64, with Rust 1.75 or later and a C compiler. The first build compiles
libvsql, which takes about 30 seconds, after that it's cached by Cargo. Other
OSes (such as FreeBSD) can't be built, since the vsql amalgamation only has the
C that V generates for these.

For the musl targets (such as `x86_64-unknown-linux-musl`), the C compiler is
`musl-gcc` (`musl-tools` on Debian and Ubuntu, or `gcc` and `musl-dev` on
Alpine). For the GNU target on Windows (`x86_64-pc-windows-gnu`), it's MinGW's
`gcc`.

On Windows (the MSVC target), libvsql is compiled with clang-cl, since the C
that V generates doesn't compile with MSVC. Install
[LLVM](https://llvm.org) (or the "C++ Clang tools for Windows" component of
Visual Studio). clang-cl is found on the `PATH` (or in
`C:\Program Files\LLVM\bin`), or set `VSQL_CLANG_CL` to its path.

## Testing

```sh
cargo test --all-features
```

CI also checks that every line of the crates runs in the tests, with
[cargo-llvm-cov](https://github.com/taiki-e/cargo-llvm-cov):

```sh
cargo llvm-cov --all-features --workspace --show-missing-lines --fail-uncovered-lines 0
```

## Updating vsql

`vsql-sys/amalgamation` is the libvsql C from a vsql release
(`vsql-VERSION-amalgamation.zip`), and its `VSQL_VERSION` file is the release
it's from. To update it to the latest release:

```sh
scripts/update-amalgamation.sh
cargo test --all-features
```

Or give a version (`scripts/update-amalgamation.sh v1.2.3`), or a zip that has
already been downloaded.

`vsql-sys/src/lib.rs` declares everything in `amalgamation/libvsql.h` by hand.
If the new header adds (or changes) a type, constant or routine, the `header`
test of `vsql-sys` fails until `lib.rs` is updated to match.

## Releasing

Publish a GitHub release with the tag `vVERSION` (such as `v1.0.1`). The
release workflow sets the version of the crates from the tag (it's `0.0.0` in
`Cargo.toml`), tests, and publishes them to crates.io.
