use std::future::Future;
use std::path::PathBuf;
use std::pin::pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::task::Context;
use std::time::Duration;

use futures_util::task::noop_waker;
use futures_util::TryStreamExt;
use sqlx::error::ErrorKind;
use sqlx::{
    Arguments, AssertSqlSafe, Column, ConnectOptions, Connection, Executor, FromRow, Row,
    SqlSafeStr, Statement, TypeInfo, Value as _, ValueRef,
};
use vsql_sqlx::{
    Vsql, VsqlArguments, VsqlConnectOptions, VsqlConnection, VsqlDatabaseError, VsqlPoolOptions,
};

async fn connect() -> VsqlConnection {
    VsqlConnection::connect("vsql::memory:").await.unwrap()
}

async fn execute(conn: &mut VsqlConnection, sql: &str) {
    sqlx::query(AssertSqlSafe(sql))
        .execute(&mut *conn)
        .await
        .unwrap();
}

async fn count(conn: &mut VsqlConnection) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM foo")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// A path for a new database file, which is removed when it's dropped.
struct TempPath(PathBuf);

impl TempPath {
    fn new() -> TempPath {
        static N: AtomicUsize = AtomicUsize::new(0);
        TempPath(std::env::temp_dir().join(format!(
            "vsql-sqlx-test-{}-{}.vsql",
            std::process::id(),
            N.fetch_add(1, Ordering::SeqCst)
        )))
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        let name = self.0.file_name().unwrap().to_str().unwrap().to_string();
        for entry in std::fs::read_dir(self.0.parent().unwrap())
            .unwrap()
            .flatten()
        {
            if entry.file_name().to_str().unwrap_or("").starts_with(&name) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

fn database_error(e: sqlx::Error) -> Box<dyn sqlx::error::DatabaseError> {
    match e {
        sqlx::Error::Database(e) => e,
        other => panic!("not a database error: {other:?}"),
    }
}

#[derive(Debug, PartialEq, FromRow)]
struct Foo {
    x: i64,
    y: Option<String>,
}

#[tokio::test]
async fn query_and_bind() {
    let mut conn = connect().await;
    execute(&mut conn, "CREATE TABLE foo (x INTEGER, y VARCHAR(10))").await;
    let result = sqlx::query("INSERT INTO foo (x, y) VALUES (?, ?)")
        .bind(1)
        .bind("a")
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(result.rows_affected(), 1);
    sqlx::query("INSERT INTO foo (x, y) VALUES (?, ?)")
        .bind(2_i64)
        .bind(None::<String>)
        .execute(&mut conn)
        .await
        .unwrap();

    let rows = sqlx::query("SELECT x, y FROM foo WHERE x > ? ORDER BY x")
        .bind(0)
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].len(), 2);
    assert_eq!(rows[0].get::<i64, _>(0), 1);
    assert_eq!(rows[0].get::<&str, _>("y"), "a");
    assert_eq!(rows[0].get::<String, _>("Y"), "a");
    assert_eq!(rows[1].get::<Option<String>, _>("y"), None);
    assert_eq!(rows[0].columns()[1].name(), "Y");
    assert!(matches!(
        rows[0].try_get::<i64, _>("z"),
        Err(sqlx::Error::ColumnNotFound(name)) if name == "z"
    ));
    assert!(matches!(
        rows[0].try_get::<i64, _>(2),
        Err(sqlx::Error::ColumnIndexOutOfBounds { index: 2, len: 2 })
    ));

    // FromRow, with the names that aren't quoted (and so are upper case).
    let foos: Vec<Foo> = sqlx::query_as("SELECT x, y FROM foo ORDER BY x")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert_eq!(
        foos,
        [
            Foo {
                x: 1,
                y: Some("a".to_string())
            },
            Foo { x: 2, y: None }
        ]
    );

    let foo: Option<Foo> = sqlx::query_as("SELECT x, y FROM foo WHERE x = ?")
        .bind(3)
        .fetch_optional(&mut conn)
        .await
        .unwrap();
    assert_eq!(foo, None);
    assert!(matches!(
        sqlx::query("SELECT x FROM foo WHERE x = 3")
            .fetch_one(&mut conn)
            .await,
        Err(sqlx::Error::RowNotFound)
    ));

    // A statement that isn't a query has no rows.
    let rows = sqlx::query("DELETE FROM foo WHERE x = 2")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert!(rows.is_empty());
    assert_eq!(count(&mut conn).await, 1);

    // The arguments of a query.
    let mut args = VsqlArguments::default();
    args.reserve(2, 0);
    args.add(5).unwrap();
    args.add(None::<i64>).unwrap();
    assert_eq!(args.len(), 2);
    let result = sqlx::query_with("INSERT INTO foo (x, y) VALUES (?, ?)", args)
        .execute(&mut conn)
        .await
        .unwrap();
    assert_eq!(result.rows_affected(), 1);
}

#[tokio::test]
async fn query_stream() {
    let mut conn = connect().await;
    execute(&mut conn, "CREATE TABLE foo (x INTEGER)").await;
    conn.call(|conn| {
        for x in 0..200 {
            conn.execute("INSERT INTO foo (x) VALUES (?)", [x])?;
        }
        Ok(())
    })
    .await
    .unwrap();

    // The rows that aren't read are dropped.
    let x: i32 = sqlx::query_scalar("SELECT x FROM foo ORDER BY x")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(x, 0);

    let mut rows = sqlx::query("SELECT x FROM foo ORDER BY x").fetch(&mut conn);
    let mut n = 0;
    while let Some(row) = rows.try_next().await.unwrap() {
        assert_eq!(row.get::<i32, _>(0), n);
        n += 1;
    }
    drop(rows);
    assert_eq!(n, 200);
    assert_eq!(count(&mut conn).await, 200);
}

#[tokio::test]
async fn types() {
    let mut conn = connect().await;

    macro_rules! round_trip {
        ($sql:expr, $t:ty, $v:expr) => {{
            let v: $t = $v;
            let got: $t = sqlx::query_scalar(concat!("VALUES CAST(? AS ", $sql, ")"))
                .bind(v.clone())
                .fetch_one(&mut conn)
                .await
                .unwrap();
            assert_eq!(got, v, "{}", $sql);
        }};
    }

    round_trip!("BOOLEAN", bool, true);
    round_trip!("SMALLINT", i8, -8);
    round_trip!("SMALLINT", i16, -16);
    round_trip!("INTEGER", i32, -32);
    round_trip!("BIGINT", i64, -64);
    round_trip!("SMALLINT", u8, 8);
    round_trip!("INTEGER", u16, 16);
    round_trip!("BIGINT", u32, 32);
    round_trip!("NUMERIC(20)", u64, u64::MAX);
    round_trip!("REAL", f32, 1.5);
    round_trip!("DOUBLE PRECISION", f64, 2.5);
    round_trip!("NUMERIC(5, 2)", String, "1.25".to_string());
    round_trip!("VARCHAR(10)", String, "abc".to_string());
    round_trip!("VARBINARY(10)", Vec<u8>, vec![1, 2, 3]);
    round_trip!(
        "DATE",
        vsql::Date,
        vsql::Date {
            year: 2024,
            month: 2,
            day: 29
        }
    );
    let time = vsql::Time {
        hour: 1,
        minute: 2,
        second: 3,
        microsecond: 4,
        offset: None,
    };
    round_trip!("TIME(6)", vsql::Time, time);
    round_trip!(
        "TIMESTAMP(6) WITH TIME ZONE",
        vsql::Timestamp,
        vsql::Timestamp {
            date: vsql::Date {
                year: 2024,
                month: 2,
                day: 29
            },
            time: vsql::Time {
                offset: Some(60),
                ..time
            },
        }
    );
    round_trip!(
        "INTERVAL YEAR TO MONTH",
        vsql::Interval,
        vsql::Interval {
            fields: vsql::IntervalFields::YearToMonth,
            months: 14,
            microseconds: 0,
        }
    );
    round_trip!(
        "INTERVAL HOUR TO SECOND",
        Duration,
        Duration::from_millis(5_400_500)
    );
    round_trip!("INTEGER", vsql::Value, vsql::Value::Integer(7));
    round_trip!("INTEGER", Option<i32>, None);
    round_trip!("INTEGER", Option<i32>, Some(1));

    // Borrowed from the row, and as parameters.
    let row = sqlx::query("VALUES ROW(CAST(? AS VARCHAR(5)), CAST(? AS VARBINARY(5)), 1.5)")
        .bind("ab")
        .bind(&b"cd"[..])
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(row.get::<&str, _>(0), "ab");
    assert_eq!(row.get::<&[u8], _>(1), b"cd");
    assert_eq!(row.get::<&str, _>(2), "1.5");
    assert!(row.try_get_unchecked::<&str, _>(1).is_err());
    assert!(row.try_get_unchecked::<&[u8], _>(0).is_err());

    // A type that the column can't be decoded as.
    let row = sqlx::query("VALUES ROW(1, 1000, CAST(NULL AS INTEGER))")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert!(matches!(
        row.try_get::<bool, _>(0),
        Err(sqlx::Error::ColumnDecode { .. })
    ));
    assert!(matches!(
        row.try_get::<i8, _>(1),
        Err(sqlx::Error::ColumnDecode { .. })
    ));
    assert!(row.try_get::<i8, _>(2).is_err());

    // The value of a column.
    let value = row.try_get_raw(2).unwrap();
    assert!(value.is_null());
    assert_eq!(value.value(), &vsql::Value::Null);
    let owned = ValueRef::to_owned(&value);
    assert!(owned.is_null());
    assert_eq!(owned.value(), &vsql::Value::Null);
    assert_eq!(owned.type_info().name(), "INTEGER");
    assert_eq!(owned.try_decode::<Option<i64>>().unwrap(), None);
    let owned = ValueRef::to_owned(&row.try_get_raw(0).unwrap());
    assert!(!owned.is_null());
    assert_eq!(owned.try_decode::<i64>().unwrap(), 1);
    assert_eq!(ValueRef::type_info(&value).name(), "INTEGER");

    // The type of a column.
    let ty = row.columns()[0].type_info();
    assert_eq!(ty.name(), "INTEGER");
    assert_eq!(ty.to_string(), "INTEGER");
    assert_eq!(ty.ty(), Some(vsql::Type::Integer));
    assert!(!ty.is_null());

    // A JSON is its JSON text, and the JSON null is "null".
    let row = sqlx::query("VALUES ROW(JSON('{\"a\": [1, 2]}'), JSON('null'), CAST(NULL AS JSON))")
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(row.columns()[0].type_info().name(), "JSON");
    assert_eq!(row.columns()[0].type_info().ty(), Some(vsql::Type::Json));
    assert_eq!(row.get::<String, _>(0), "{\"a\":[1,2]}");
    assert_eq!(row.get::<&str, _>(1), "null");
    assert_eq!(row.get::<Option<String>, _>(2), None);

    let any = <vsql::Value as sqlx::Type<Vsql>>::type_info();
    assert!(any.is_null());
    assert_eq!(any.name(), "NULL");

    // A parameter that can't be converted.
    let err = sqlx::query("VALUES CAST(? AS INTERVAL DAY TO SECOND)")
        .bind(Duration::MAX)
        .fetch_one(&mut conn)
        .await
        .unwrap_err();
    assert!(matches!(err, sqlx::Error::Encode(_)), "{err:?}");
    let mut args = VsqlArguments::default();
    args.add(Duration::MAX).unwrap_err();
    assert_eq!(args.len(), 0);
}

#[cfg(feature = "chrono")]
#[tokio::test]
async fn chrono_types() {
    use chrono::{DateTime, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Utc};

    let mut conn = connect().await;
    let date = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
    let time = NaiveTime::from_hms_micro_opt(1, 2, 3, 4).unwrap();
    let row = sqlx::query("VALUES ROW(CAST(? AS DATE), CAST(? AS TIME(6)), CAST(? AS TIMESTAMP(6)), CAST(? AS TIMESTAMP(6) WITH TIME ZONE), CAST(? AS TIMESTAMP(6) WITH TIME ZONE), CAST(? AS INTERVAL DAY TO SECOND), CAST(? AS INTERVAL YEAR TO MONTH))")
        .bind(date)
        .bind(time)
        .bind(date.and_time(time))
        .bind(date.and_time(time).and_utc().fixed_offset())
        .bind(date.and_time(time).and_utc())
        .bind(TimeDelta::seconds(90))
        .bind(Months::new(14))
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(row.get::<NaiveDate, _>(0), date);
    assert_eq!(row.get::<NaiveTime, _>(1), time);
    assert_eq!(row.get::<NaiveDateTime, _>(2), date.and_time(time));
    assert_eq!(
        row.get::<DateTime<chrono::FixedOffset>, _>(3),
        date.and_time(time).and_utc()
    );
    assert_eq!(
        row.get::<DateTime<Utc>, _>(4),
        date.and_time(time).and_utc()
    );
    assert_eq!(row.get::<TimeDelta, _>(5), TimeDelta::seconds(90));
    assert_eq!(row.get::<Months, _>(6), Months::new(14));
}

#[cfg(feature = "time")]
#[tokio::test]
async fn time_types() {
    use time::{Date, Month, OffsetDateTime, PrimitiveDateTime, Time};

    let mut conn = connect().await;
    let date = Date::from_calendar_date(2024, Month::February, 29).unwrap();
    let time = Time::from_hms_micro(1, 2, 3, 4).unwrap();
    let row = sqlx::query("VALUES ROW(CAST(? AS DATE), CAST(? AS TIME(6)), CAST(? AS TIMESTAMP(6)), CAST(? AS TIMESTAMP(6) WITH TIME ZONE), CAST(? AS INTERVAL DAY TO SECOND))")
        .bind(date)
        .bind(time)
        .bind(PrimitiveDateTime::new(date, time))
        .bind(PrimitiveDateTime::new(date, time).assume_utc())
        .bind(time::Duration::seconds(90))
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(row.get::<Date, _>(0), date);
    assert_eq!(row.get::<Time, _>(1), time);
    assert_eq!(
        row.get::<PrimitiveDateTime, _>(2),
        PrimitiveDateTime::new(date, time)
    );
    assert_eq!(
        row.get::<OffsetDateTime, _>(3),
        PrimitiveDateTime::new(date, time).assume_utc()
    );
    assert_eq!(row.get::<time::Duration, _>(4), time::Duration::seconds(90));
}

#[cfg(feature = "rust_decimal")]
#[tokio::test]
async fn rust_decimal_types() {
    use rust_decimal::Decimal;

    let mut conn = connect().await;
    let d = Decimal::new(-125, 2);
    let got: Decimal = sqlx::query_scalar("VALUES CAST(? AS NUMERIC(5, 2))")
        .bind(d)
        .fetch_one(&mut conn)
        .await
        .unwrap();
    assert_eq!(got, d);
}

#[tokio::test]
async fn errors() {
    let mut conn = connect().await;
    conn.call(|conn| {
        conn.execute_batch(
            "CREATE TABLE p (id INTEGER PRIMARY KEY);
             CREATE TABLE c (id INTEGER NOT NULL CHECK (id > 0) REFERENCES p (id));
             INSERT INTO p (id) VALUES (1);",
        )
    })
    .await
    .unwrap();

    let err = database_error(
        sqlx::query("INSERT INTO p (id) VALUES (1)")
            .execute(&mut conn)
            .await
            .unwrap_err(),
    );
    assert_eq!(err.code().as_deref(), Some("23505"));
    assert_eq!(err.kind(), ErrorKind::UniqueViolation);
    assert!(err.is_unique_violation());
    assert_eq!(err.constraint(), Some("P_PRIMARY_KEY"));
    assert_eq!(err.table(), Some("P"));
    assert!(!err.message().is_empty());
    assert!(err.to_string().contains("23505"));
    assert!(std::error::Error::source(&*err).is_some());
    let vsql_error = err.downcast_ref::<VsqlDatabaseError>().vsql_error();
    assert_eq!(vsql_error.sqlstate(), Some("23505"));

    for (sql, kind) in [
        (
            "INSERT INTO c (id) VALUES (2)",
            ErrorKind::ForeignKeyViolation,
        ),
        (
            "INSERT INTO c (id) VALUES (NULL)",
            ErrorKind::NotNullViolation,
        ),
        ("INSERT INTO c (id) VALUES (-1)", ErrorKind::CheckViolation),
        ("INSERT INTO nope (id) VALUES (1)", ErrorKind::Other),
    ] {
        let err = database_error(sqlx::query(sql).execute(&mut conn).await.unwrap_err());
        assert_eq!(err.kind(), kind, "{sql}: {err}");
    }

    // An error that isn't from vsql's SQL has no code.
    let err = database_error(
        sqlx::query("VALUES CAST(? AS INTEGER)")
            .bind(1)
            .bind(2)
            .fetch_all(&mut conn)
            .await
            .unwrap_err(),
    );
    assert_eq!(err.code(), None);
    assert_eq!(err.constraint(), None);
    assert_eq!(err.table(), None);
    assert!(err.message().contains("parameters"), "{}", err.message());
    let mut err = err;
    assert!(err.as_error_mut().is::<VsqlDatabaseError>());
    assert!(err.into_error().to_string().contains("parameters"));
}

#[tokio::test]
async fn transactions() {
    let mut conn = connect().await;
    execute(&mut conn, "CREATE TABLE foo (x INTEGER)").await;

    let mut tx = conn.begin().await.unwrap();
    assert!(tx.is_in_transaction());
    sqlx::query("INSERT INTO foo (x) VALUES (1)")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert!(!conn.is_in_transaction());

    let mut tx = conn.begin().await.unwrap();
    execute(&mut tx, "INSERT INTO foo (x) VALUES (2)").await;
    tx.rollback().await.unwrap();
    assert_eq!(count(&mut conn).await, 1);

    // Dropping a transaction rolls it back.
    {
        let mut tx = conn.begin().await.unwrap();
        execute(&mut tx, "INSERT INTO foo (x) VALUES (3)").await;
    }
    assert!(!conn.is_in_transaction());
    assert_eq!(count(&mut conn).await, 1);

    // A transaction in a transaction is a savepoint.
    let mut tx = conn.begin().await.unwrap();
    execute(&mut tx, "INSERT INTO foo (x) VALUES (4)").await;
    {
        let mut sp = tx.begin().await.unwrap();
        execute(&mut sp, "INSERT INTO foo (x) VALUES (5)").await;
        {
            let mut sp2 = sp.begin().await.unwrap();
            execute(&mut sp2, "INSERT INTO foo (x) VALUES (6)").await;
            sp2.rollback().await.unwrap();
        }
        {
            let mut sp2 = sqlx::Acquire::begin(&mut sp).await.unwrap();
            execute(&mut sp2, "INSERT INTO foo (x) VALUES (7)").await;
        }
        sp.commit().await.unwrap();
    }
    tx.commit().await.unwrap();
    let xs: Vec<i32> = sqlx::query_scalar("SELECT x FROM foo ORDER BY x")
        .fetch_all(&mut conn)
        .await
        .unwrap();
    assert_eq!(xs, [1, 4, 5]);

    // With a closure.
    conn.transaction(|tx| {
        Box::pin(async move {
            sqlx::query("INSERT INTO foo (x) VALUES (8)")
                .execute(&mut **tx)
                .await
        })
    })
    .await
    .unwrap();
    assert_eq!(count(&mut conn).await, 4);

    let err = conn.begin_with("START TRANSACTION").await.unwrap_err();
    assert!(matches!(err, sqlx::Error::InvalidArgument(_)), "{err:?}");
    assert!(!conn.is_in_transaction());
}

#[tokio::test]
async fn commit_fails() {
    let mut conn = connect().await;
    execute(
        &mut conn,
        "CREATE TABLE foo (x INTEGER, CONSTRAINT u UNIQUE (x) DEFERRABLE INITIALLY DEFERRED)",
    )
    .await;

    // The transaction ends, and then sqlx rolls it back (which does nothing).
    let mut tx = conn.begin().await.unwrap();
    execute(&mut tx, "INSERT INTO foo (x) VALUES (1)").await;
    execute(&mut tx, "INSERT INTO foo (x) VALUES (1)").await;
    let err = database_error(tx.commit().await.unwrap_err());
    assert_eq!(err.code().as_deref(), Some("40002"), "{err}");
    assert!(!conn.is_in_transaction());

    execute(&mut conn, "INSERT INTO foo (x) VALUES (2)").await;
    let mut tx = conn.begin().await.unwrap();
    execute(&mut tx, "INSERT INTO foo (x) VALUES (3)").await;
    tx.commit().await.unwrap();
    assert_eq!(count(&mut conn).await, 2);
}

fn poll_once<F: Future>(f: F) {
    let waker = noop_waker();
    let mut f = pin!(f);
    assert!(f
        .as_mut()
        .poll(&mut Context::from_waker(&waker))
        .is_pending());
}

#[tokio::test]
async fn dropped_begin() {
    let mut conn = connect().await;
    execute(&mut conn, "CREATE TABLE foo (x INTEGER)").await;

    // The connection's thread waits, so that the transaction is started
    // after its future is dropped.
    let (go, wait) = std::sync::mpsc::channel::<()>();
    poll_once(conn.call(move |_| {
        wait.recv().unwrap();
        Ok(())
    }));
    poll_once(conn.begin());
    go.send(()).unwrap();

    // The transaction is rolled back before the next statement.
    assert!(!conn.is_in_transaction());
    execute(&mut conn, "INSERT INTO foo (x) VALUES (1)").await;
    let mut tx = conn.begin().await.unwrap();
    execute(&mut tx, "INSERT INTO foo (x) VALUES (2)").await;
    tx.commit().await.unwrap();
    assert!(conn.call(|conn| Ok(conn.is_autocommit())).await.unwrap());
    assert_eq!(count(&mut conn).await, 2);
}

#[tokio::test]
async fn begin_fails() {
    let mut conn = connect().await;
    // A transaction that vsql_sqlx doesn't know about.
    conn.call(|conn| {
        std::mem::forget(conn.unchecked_transaction()?);
        Ok(())
    })
    .await
    .unwrap();
    assert!(conn.begin().await.is_err());
    assert!(!conn.is_in_transaction());
}

#[tokio::test]
async fn prepare() {
    let mut conn = connect().await;
    execute(
        &mut conn,
        "CREATE TABLE foo (x INTEGER NOT NULL, y VARCHAR(10))",
    )
    .await;
    execute(&mut conn, "INSERT INTO foo (x, y) VALUES (1, 'a')").await;

    let sql = "SELECT x, y FROM foo WHERE x = ?";
    let stmt = (&mut conn).prepare(sql.into_sql_str()).await.unwrap();
    assert_eq!(stmt.sql().as_str(), sql);
    assert_eq!(stmt.clone().into_sql().as_str(), sql);
    assert_eq!(stmt.parameters(), Some(sqlx::Either::Right(1)));
    assert_eq!(stmt.columns().len(), 2);
    let y = stmt.column("y");
    assert_eq!((y.name(), y.ordinal()), ("Y", 1));
    assert_eq!(y.type_info().ty(), Some(vsql::Type::CharacterVarying));
    assert!(y.is_nullable());
    assert!(!stmt.column(0).is_nullable());
    assert!(matches!(
        stmt.try_column("z"),
        Err(sqlx::Error::ColumnNotFound(_))
    ));
    assert!(stmt.try_column(2).is_err());

    let stmt = stmt.clone();
    let row = stmt.query().bind(1).fetch_one(&mut conn).await.unwrap();
    assert_eq!(row.get::<String, _>(1), "a");

    assert!((&mut conn)
        .prepare("SELECT nope".into_sql_str())
        .await
        .is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pool() {
    let path = TempPath::new();
    let options = VsqlConnectOptions::new().filename(&path.0);
    let pool = VsqlPoolOptions::new()
        .max_connections(2)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::query("CREATE TABLE foo (x INTEGER)")
        .execute(&pool)
        .await
        .unwrap();

    let tasks: Vec<_> = (0..4)
        .map(|x| {
            let pool = pool.clone();
            tokio::spawn(async move {
                sqlx::query("INSERT INTO foo (x) VALUES (?)")
                    .bind(x)
                    .execute(&pool)
                    .await
            })
        })
        .collect();
    for task in tasks {
        task.await.unwrap().unwrap();
    }

    let mut tx = pool.begin().await.unwrap();
    execute(&mut tx, "INSERT INTO foo (x) VALUES (4)").await;
    tx.commit().await.unwrap();

    let mut pooled = pool.acquire().await.unwrap();
    let conn = sqlx::Acquire::acquire(&mut pooled).await.unwrap();
    assert_eq!(count(conn).await, 5);
    // close waits for every connection to be returned to the pool.
    drop(pooled);
    pool.close().await;
}

#[tokio::test]
async fn connect_options() {
    let memory: VsqlConnectOptions = "vsql::memory:".parse().unwrap();
    assert_eq!(memory.get_filename(), None);
    assert_eq!(memory.to_url_lossy().as_str(), "vsql::memory:");
    assert_eq!(VsqlConnectOptions::default().get_filename(), None);

    for url in ["vsql:foo.vsql", "vsql://foo.vsql"] {
        let options: VsqlConnectOptions = url.parse().unwrap();
        assert_eq!(options.get_filename(), Some("foo.vsql".as_ref()), "{url}");
    }
    let url = VsqlConnectOptions::new()
        .filename("/a/b.vsql")
        .to_url_lossy();
    assert_eq!(url.as_str(), "vsql:/a/b.vsql");
    let options = VsqlConnectOptions::from_url(&url).unwrap();
    assert_eq!(options.get_filename(), Some("/a/b.vsql".as_ref()));

    let err = "sqlite::memory:".parse::<VsqlConnectOptions>().unwrap_err();
    assert!(matches!(err, sqlx::Error::Configuration(_)), "{err:?}");

    // The database can't be opened.
    let bad = std::env::temp_dir().join("vsql-sqlx-no-such-directory/foo.vsql");
    let err = VsqlConnectOptions::new()
        .filename(bad)
        .connect()
        .await
        .unwrap_err();
    assert!(matches!(err, sqlx::Error::Database(_)), "{err:?}");

    // Logging.
    let mut conn = VsqlConnectOptions::new()
        .log_statements(log::LevelFilter::Info)
        .log_slow_statements(log::LevelFilter::Warn, Duration::from_secs(1))
        .disable_statement_logging()
        .connect()
        .await
        .unwrap();
    execute(&mut conn, "VALUES 1").await;
    assert!(format!("{conn:?}").starts_with("VsqlConnection"));
    assert!(format!("{memory:?}").starts_with("VsqlConnectOptions"));
}

#[tokio::test]
async fn connection() {
    let mut conn = connect().await;
    conn.ping().await.unwrap();
    assert!(!conn.should_flush());
    conn.flush().await.unwrap();
    conn.shrink_buffers();
    let err = conn
        .call(|conn| conn.execute("nope", ()))
        .await
        .unwrap_err();
    assert!(matches!(err, sqlx::Error::Database(_)), "{err:?}");
    conn.close().await.unwrap();

    connect().await.close_hard().await.unwrap();

    // A connection that's dropped (in a transaction) is closed by its thread.
    let mut conn = connect().await;
    let tx = conn.begin().await.unwrap();
    std::mem::forget(tx);
    drop(conn);
}

#[tokio::test]
async fn crash() {
    let mut conn = connect().await;
    let err = conn
        .call(|_| -> vsql::Result<()> { panic!("crash") })
        .await
        .unwrap_err();
    assert!(matches!(err, sqlx::Error::WorkerCrashed), "{err:?}");

    let err = sqlx::query("VALUES 1")
        .fetch_all(&mut conn)
        .await
        .unwrap_err();
    assert!(matches!(err, sqlx::Error::WorkerCrashed), "{err:?}");
    assert!(matches!(conn.ping().await, Err(sqlx::Error::WorkerCrashed)));
}
