# vsql-diesel

A [Diesel](https://diesel.rs) backend for
[vsql](https://github.com/elliotchance/vsql), a single file or in-memory SQL
database (see the [`vsql`](https://docs.rs/vsql) crate).

```toml
[dependencies]
diesel = "2.4"
vsql-diesel = "1"
```

```rust
use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use vsql_diesel::VsqlConnection;

diesel::table! {
    users (id) {
        id -> Integer,
        name -> Text,
    }
}

#[derive(Queryable, Selectable, Insertable)]
#[diesel(table_name = users)]
#[diesel(check_for_backend(vsql_diesel::Vsql))]
struct User {
    id: i32,
    name: String,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut conn = VsqlConnection::establish("test.vsql")?; // Or ":memory:".
    conn.batch_execute("CREATE TABLE users (id INTEGER PRIMARY KEY, name VARCHAR(100))")?;

    diesel::insert_into(users::table)
        .values(&User { id: 1, name: "Alice".to_string() })
        .execute(&mut conn)?;

    conn.transaction(|conn| {
        diesel::update(users::table.find(1))
            .set(users::name.eq("Alicia"))
            .execute(conn)
    })?;

    for user in users::table.select(User::as_select()).load(&mut conn)? {
        println!("{} {}", user.id, user.name);
    }

    Ok(())
}
```

A name in a `table!` that doesn't have an upper case letter is upper cased in
SQL, so `users` is the table that `CREATE TABLE users (...)` creates. vsql
doesn't have `RETURNING`, `ON CONFLICT` or window functions, so the query
builder doesn't allow them. A transaction in a transaction is a savepoint.

See the [documentation](https://docs.rs/vsql-diesel) for the types. The
`chrono`, `time` and `numeric` (`BigDecimal`) features add the Rust types of
dates, times and `NUMERIC`, and the `r2d2` feature makes `VsqlConnection`
usable with `diesel::r2d2::ConnectionManager`.

It needs Rust 1.88 or later (for Diesel 2.4).
