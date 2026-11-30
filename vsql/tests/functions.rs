// Custom functions (Connection::create_function) and virtual tables
// (Connection::create_virtual_table), with the examples that vsql and its
// clients share.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use vsql::{
    params, Arguments, Connection, Date, Error, Interval, IntervalFields, ReadParam, Time,
    Timestamp, Value,
};

fn memory() -> Connection {
    Connection::open_in_memory().unwrap()
}

/// no_pennies rounds an amount to 0.05. It's NULL for NULL, and a negative
/// amount is an error.
fn no_pennies(args: &Arguments) -> vsql::Result<Option<f64>> {
    let Some(amount) = args.get::<Option<f64>>(0)? else {
        return Ok(None);
    };
    if amount < 0.0 {
        return Err(Error::sql("22003", "amount is negative"));
    }
    Ok(Some((amount / 0.05).round() * 0.05))
}

/// The CREATE FUNCTION for "name(params) type".
fn function(signature: &str) -> String {
    let mut depth = 0;
    let close = signature
        .char_indices()
        .find(|&(_, c)| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            c == ')' && depth == 0
        })
        .unwrap()
        .0;
    let (params, returns) = signature.split_at(close + 1);
    format!("CREATE FUNCTION {params} RETURNS {returns} LANGUAGE C NO SQL EXTERNAL")
}

fn value(conn: &Connection, sql: &str) -> vsql::Result<Value> {
    conn.query_row(sql, (), |r| r.get(0))
}

fn sqlstate<T: std::fmt::Debug>(result: vsql::Result<T>) -> String {
    result.unwrap_err().sqlstate().unwrap_or("none").to_string()
}

#[test]
fn custom_function() {
    let conn = memory();
    conn.create_function(
        "CREATE FUNCTION no_pennies(amount DOUBLE PRECISION) \
         RETURNS DOUBLE PRECISION LANGUAGE C NO SQL EXTERNAL",
        no_pennies,
    )
    .unwrap();
    conn.execute_batch(
        "CREATE TABLE products (product_name VARCHAR(50), price DOUBLE PRECISION);
         INSERT INTO products VALUES ('Coffee', 3.47), ('Tea', NULL);",
    )
    .unwrap();

    let mut stmt = conn
        .prepare(
            "SELECT product_name, no_pennies(price) AS total FROM products ORDER BY product_name",
        )
        .unwrap();
    let rows: Vec<(String, Option<f64>)> = stmt
        .query_map((), |r| Ok((r.get(0)?, r.get(1)?)))
        .unwrap()
        .collect::<vsql::Result<_>>()
        .unwrap();
    assert_eq!(rows[0].0, "Coffee");
    assert!((rows[0].1.unwrap() - 3.45).abs() < 1e-9, "{rows:?}");
    assert_eq!(rows[1], ("Tea".to_string(), None));

    let err = value(&conn, "VALUES no_pennies(-1.0)").unwrap_err();
    assert_eq!(err.sqlstate(), Some("22003"), "{err}");
    assert!(err.to_string().contains("amount is negative"), "{err}");

    // A parameter needs a CAST.
    let total: f64 = conn
        .query_row(
            "VALUES no_pennies(CAST(? AS DOUBLE PRECISION))",
            [1.01],
            |r| r.get(0),
        )
        .unwrap();
    assert!((total - 1.0).abs() < 1e-9);
}

#[test]
fn registration_errors() {
    let conn = memory();
    let f = |_: &Arguments| Ok(1);
    conn.create_function(&function("answer() INTEGER"), f)
        .unwrap();
    assert_eq!(
        sqlstate(conn.create_function(&function("answer() INTEGER"), f)),
        "42723"
    );
    for (create, want) in [
        ("nope", "42601"),
        ("CREATE FUNCTION two(x INTEGER", "42601"),
        (&function("three(x) INTEGER"), "42601"),
        (&function("four(x NOPE) INTEGER"), "42601"),
        // It's an old prototype, or doesn't have LANGUAGE C and NO SQL.
        ("five() INTEGER", "42601"),
        (
            "CREATE FUNCTION six() RETURNS INTEGER NO SQL EXTERNAL",
            "42601",
        ),
        (
            "CREATE FUNCTION seven() RETURNS INTEGER LANGUAGE C EXTERNAL",
            "42601",
        ),
        // Valid, but not supported.
        (
            "CREATE FUNCTION eight() RETURNS INTEGER LANGUAGE C NO SQL DETERMINISTIC EXTERNAL",
            "0A000",
        ),
    ] {
        assert_eq!(sqlstate(conn.create_function(create, f)), want, "{create}");
    }

    let rows = |_: &mut vsql::VirtualTableRows| Ok(());
    conn.create_virtual_table("CREATE VIRTUAL TABLE t (x INTEGER)", rows)
        .unwrap();
    assert_eq!(
        sqlstate(conn.create_virtual_table("CREATE VIRTUAL TABLE t (x INTEGER)", rows)),
        "42P07"
    );
    for create in [
        "CREATE VIRTUAL TABLE u",
        "CREATE VIRTUAL TABLE u (x INTEGER",
        // Only a name and a type for each column.
        "CREATE TABLE u (x INTEGER)",
        "CREATE VIRTUAL TABLE u (x INTEGER NOT NULL)",
        "CREATE VIRTUAL TABLE u (x INTEGER DEFAULT 1)",
    ] {
        assert_eq!(
            sqlstate(conn.create_virtual_table(create, rows)),
            "42601",
            "{create}"
        );
    }
}

#[test]
fn callback_errors() {
    let conn = memory();
    conn.create_function(&function("not_sql(x INTEGER) INTEGER"), |args| {
        args.get::<i64>(1)
    })
    .unwrap();
    conn.create_function(&function("wrong_type(x INTEGER) INTEGER"), |args| {
        args.get::<String>(0)
    })
    .unwrap();
    conn.create_function(&function("panics() INTEGER"), |_| -> vsql::Result<i64> {
        panic!("it panicked")
    })
    .unwrap();
    conn.create_function(
        &function("panics_with(x INTEGER) INTEGER"),
        |args| -> vsql::Result<i64> { panic!("it panicked with {}", args.get::<i64>(0)?) },
    )
    .unwrap();
    conn.create_function(
        &function("panics_any() INTEGER"),
        |_| -> vsql::Result<i64> { std::panic::panic_any(42) },
    )
    .unwrap();
    conn.create_function(&function("warning() INTEGER"), |_| -> vsql::Result<i64> {
        Err(Error::sql("01000", "a warning"))
    })
    .unwrap();

    for (sql, message) in [
        ("VALUES not_sql(1)", "no column 1"),
        ("VALUES wrong_type(1)", "INTEGER"),
        ("VALUES panics()", "it panicked"),
        ("VALUES panics_with(7)", "it panicked with 7"),
        ("VALUES panics_any()", "the function panicked"),
    ] {
        let err = value(&conn, sql).unwrap_err();
        assert_eq!(err.sqlstate(), Some("38000"), "{sql}: {err}");
        assert!(err.to_string().contains(message), "{sql}: {err}");
    }

    // A result that can't be cast to the return type is vsql's error.
    conn.create_function(&function("not_a_number() INTEGER"), |_| Ok("abc"))
        .unwrap();
    let err = value(&conn, "VALUES not_a_number()").unwrap_err();
    assert_ne!(err.sqlstate(), Some("38000"), "{err}");

    // A warning can't be an error.
    assert_eq!(sqlstate(value(&conn, "VALUES warning()")), "HY024");

    // The connection still works.
    assert_eq!(value(&conn, "VALUES 1").unwrap(), Value::Integer(1));
}

#[test]
fn argument_types() {
    let conn = memory();
    // Each function returns its argument (which shows that it was read as the
    // parameter's type), and how many arguments it got.
    let echo = |args: &Arguments| {
        assert_eq!(args.len(), 1);
        assert!(!args.is_empty());
        Ok(args.get_ref(0)?.clone())
    };
    for ty in [
        "SMALLINT",
        "BIGINT",
        "REAL",
        "BOOLEAN",
        "NUMERIC(10, 2)",
        "DECFLOAT(16)",
        "VARCHAR(1000)",
        "VARBINARY(1000)",
        "DATE",
        "TIME(6) WITH TIME ZONE",
        "TIMESTAMP(6)",
    ] {
        let name = format!("echo_{}", ty.split(['(', ' ']).next().unwrap());
        // The parameter has no name.
        conn.create_function(&function(&format!("{name}({ty}) {ty}")), echo)
            .unwrap();
    }
    let long = "é".repeat(300);
    let bytes: Vec<u8> = (0..300u32).map(|i| i as u8).collect();
    for (sql, want) in [
        (
            "VALUES echo_SMALLINT(CAST(-2 AS SMALLINT))",
            Value::Integer(-2),
        ),
        ("VALUES echo_BIGINT(CAST(NULL AS BIGINT))", Value::Null),
        ("VALUES echo_REAL(CAST(1.5 AS REAL))", Value::Double(1.5)),
        ("VALUES echo_BOOLEAN(TRUE)", Value::Boolean(true)),
        (
            "VALUES echo_NUMERIC(CAST(1.25 AS NUMERIC(10, 2)))",
            Value::Numeric("1.25".into()),
        ),
        (
            "VALUES echo_DECFLOAT(CAST(1.5 AS DECFLOAT(16)))",
            Value::DecFloat("1.5".into()),
        ),
        (
            "VALUES echo_VARCHAR(CAST('' AS VARCHAR(1000)))",
            Value::Text(String::new()),
        ),
        (
            "VALUES echo_VARCHAR(CAST(NULL AS VARCHAR(1000)))",
            Value::Null,
        ),
        (
            "VALUES echo_VARBINARY(CAST(X'' AS VARBINARY(1000)))",
            Value::Binary(vec![]),
        ),
        (
            "VALUES echo_DATE(DATE '2026-11-20')",
            Value::Date(Date {
                year: 2026,
                month: 11,
                day: 20,
            }),
        ),
    ] {
        assert_eq!(value(&conn, sql).unwrap(), want, "{sql}");
    }

    // Values that are longer than the first buffer.
    let got: String = conn
        .query_row(
            "VALUES echo_VARCHAR(CAST(? AS VARCHAR(1000)))",
            [&long],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(got, long);
    let got: Vec<u8> = conn
        .query_row(
            "VALUES echo_VARBINARY(CAST(? AS VARBINARY(1000)))",
            [&bytes],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(got, bytes);

    let time = Time {
        hour: 1,
        minute: 2,
        second: 3,
        microsecond: 0,
        offset: Some(330),
    };
    assert_eq!(
        value(&conn, "VALUES echo_TIME(TIME '01:02:03+05:30')").unwrap(),
        Value::Time(time)
    );
    let ts = Timestamp {
        date: Date {
            year: 2026,
            month: 11,
            day: 20,
        },
        time: Time {
            hour: 1,
            minute: 2,
            second: 3,
            microsecond: 500_000,
            offset: None,
        },
    };
    assert_eq!(
        value(
            &conn,
            "VALUES echo_TIMESTAMP(TIMESTAMP '2026-11-20 01:02:03.5')"
        )
        .unwrap(),
        Value::Timestamp(ts)
    );
}

#[test]
fn interval_argument() {
    let conn = memory();
    conn.create_function(
        &function("add_day(i INTERVAL DAY TO SECOND) INTERVAL DAY TO SECOND"),
        |args| {
            let mut i: Interval = args.get(0)?;
            i.microseconds += 86_400_000_000;
            Ok(i)
        },
    )
    .unwrap();
    let got = value(&conn, "VALUES add_day(INTERVAL '1 01:01:01' DAY TO SECOND)").unwrap();
    assert_eq!(
        got,
        Value::Interval(Interval {
            fields: IntervalFields::DayToSecond,
            months: 0,
            microseconds: 2 * 86_400_000_000 + 3_661_000_000,
        })
    );
}

#[test]
fn interval_qualifiers() {
    let conn = memory();
    // A year-month interval with a precision.
    conn.create_function(
        &function("next_month(i INTERVAL YEAR(3) TO MONTH) INTERVAL YEAR(3) TO MONTH"),
        |args| {
            let mut i: Interval = args.get(0)?;
            i.months += 1;
            Ok(i)
        },
    )
    .unwrap();
    assert_eq!(
        value(&conn, "VALUES next_month(INTERVAL '-1-02' YEAR TO MONTH)").unwrap(),
        Value::Interval(Interval {
            fields: IntervalFields::YearToMonth,
            months: -13,
            microseconds: 0,
        })
    );

    // A day-time interval is a Duration, and a result (a DAY TO SECOND) is
    // cast to the return type.
    conn.create_function(
        &function("as_hours(s INTERVAL SECOND(5, 3)) INTERVAL HOUR TO MINUTE"),
        |args| args.get::<std::time::Duration>(0),
    )
    .unwrap();
    assert_eq!(
        value(&conn, "VALUES as_hours(INTERVAL '5400' SECOND(5))").unwrap(),
        Value::Interval(Interval {
            fields: IntervalFields::HourToMinute,
            months: 0,
            microseconds: 5_400_000_000,
        })
    );

    // A parameter without a name, and a NULL.
    conn.create_function(
        "CREATE FUNCTION is_null(INTERVAL DAY) RETURNS BOOLEAN LANGUAGE C NO SQL EXTERNAL",
        |args| Ok(args.get::<Option<Interval>>(0)?.is_none()),
    )
    .unwrap();
    assert_eq!(
        value(&conn, "VALUES is_null(CAST(NULL AS INTERVAL DAY))").unwrap(),
        Value::Boolean(true)
    );
    assert_eq!(
        value(&conn, "VALUES is_null(INTERVAL '3' DAY)").unwrap(),
        Value::Boolean(false)
    );
}

#[test]
fn large_object_parameters() {
    // A CLOB parameter takes a character string, and a BLOB a binary string.
    let conn = memory();
    conn.create_function(&function("clob_len(c CLOB) INTEGER"), |args| {
        Ok(args.get::<String>(0)?.len() as i64)
    })
    .unwrap();
    conn.create_function(&function("blob_len(b BLOB) INTEGER"), |args| {
        Ok(args.get::<Vec<u8>>(0)?.len() as i64)
    })
    .unwrap();
    assert_eq!(
        value(&conn, "VALUES clob_len('abc')").unwrap(),
        Value::Integer(3)
    );
    assert_eq!(
        value(&conn, "VALUES clob_len(CAST('abcd' AS VARCHAR(10)))").unwrap(),
        Value::Integer(4)
    );
    assert_eq!(
        value(&conn, "VALUES blob_len(X'010203')").unwrap(),
        Value::Integer(3)
    );
    assert_eq!(
        value(&conn, "VALUES blob_len(CAST(X'01' AS VARBINARY(10)))").unwrap(),
        Value::Integer(1)
    );
}

#[test]
fn nan_and_infinity_results() {
    // A result that isn't a number (or is infinite) is out of range.
    let conn = memory();
    conn.create_function(
        &function("nan(x DOUBLE PRECISION) DOUBLE PRECISION"),
        |args| Ok(args.get::<f64>(0)? / 0.0),
    )
    .unwrap();
    assert_eq!(sqlstate(value(&conn, "VALUES nan(0.0E0)")), "22003");
    assert_eq!(sqlstate(value(&conn, "VALUES nan(1.0E0)")), "22003");
}

#[test]
fn returns_null_on_null_input() {
    let conn = memory();
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    conn.create_function(
        "CREATE FUNCTION twice(x INTEGER) RETURNS INTEGER LANGUAGE C NO SQL \
         RETURNS NULL ON NULL INPUT EXTERNAL",
        move |args| {
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(args.get::<i64>(0)? * 2)
        },
    )
    .unwrap();
    assert_eq!(
        value(&conn, "VALUES twice(21)").unwrap(),
        Value::Integer(42)
    );
    assert_eq!(
        value(&conn, "VALUES twice(CAST(NULL AS INTEGER))").unwrap(),
        Value::Null
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn datetime_results() {
    let conn = memory();
    // 23:30 at -01:00 is 00:30 UTC on the next day (and month).
    let ts = Timestamp {
        date: Date {
            year: 2026,
            month: 11,
            day: 30,
        },
        time: Time {
            hour: 23,
            minute: 30,
            second: 0,
            microsecond: 0,
            offset: Some(-60),
        },
    };
    let local = Timestamp {
        time: Time {
            offset: None,
            ..ts.time
        },
        ..ts
    };
    for ty in ["DATE", "TIME", "TIME WITH TIME ZONE", "TIMESTAMP"] {
        let name = format!("ts_{}", ty.replace(' ', "_"));
        conn.create_function(&function(&format!("{name}() {ty}")), move |_| {
            Ok(Value::Timestamp(ts))
        })
        .unwrap();
    }
    conn.create_function(&function("local_date() DATE"), move |_| {
        Ok(Value::Timestamp(local))
    })
    .unwrap();
    conn.create_function(&function("time_utc() TIME"), move |_| {
        Ok(Value::Time(ts.time))
    })
    .unwrap();

    let date = |year, month, day| Date { year, month, day };
    let time = |hour, minute, offset| Time {
        hour,
        minute,
        second: 0,
        microsecond: 0,
        offset,
    };
    for (sql, want) in [
        ("VALUES ts_DATE()", Value::Date(date(2026, 12, 1))),
        ("VALUES ts_TIME()", Value::Time(time(0, 30, None))),
        (
            "VALUES ts_TIME_WITH_TIME_ZONE()",
            Value::Time(time(23, 30, Some(-60))),
        ),
        (
            "VALUES ts_TIMESTAMP()",
            Value::Timestamp(Timestamp {
                date: date(2026, 12, 1),
                time: time(0, 30, None),
            }),
        ),
        ("VALUES local_date()", Value::Date(date(2026, 11, 30))),
        ("VALUES time_utc()", Value::Time(time(0, 30, None))),
    ] {
        assert_eq!(value(&conn, sql).unwrap(), want, "{sql}");
    }
}

#[test]
fn virtual_table() {
    let conn = memory();
    let reads = Arc::new(());
    let counter = Arc::clone(&reads);
    conn.create_virtual_table(
        "CREATE VIRTUAL TABLE produce (name VARCHAR(50), price NUMERIC(5, 2), organic BOOLEAN, picked DATE)",
        move |rows| {
            let _ = &counter;
            rows.add_row(params!["Apple", "0.42", true, "2026-11-20"])?;
            rows.add_row(params!["Banana", "0.28", false, "2026-11-25"])?;
            rows.add_row(params!["Avocado", "1.67", true, None::<&str>])
        },
    )
    .unwrap();

    let sql = "SELECT name, price, picked FROM produce WHERE organic ORDER BY price";
    // It's read again each time.
    for _ in 0..2 {
        let mut stmt = conn.prepare(sql).unwrap();
        let rows: Vec<(String, String, Option<String>)> = stmt
            .query_map((), |r| {
                let picked: Option<Date> = r.get(2)?;
                Ok((r.get(0)?, r.get(1)?, picked.map(|d| d.to_string())))
            })
            .unwrap()
            .collect::<vsql::Result<_>>()
            .unwrap();
        assert_eq!(
            rows,
            [
                (
                    "Apple".to_string(),
                    "0.42".to_string(),
                    Some("2026-11-20".to_string())
                ),
                ("Avocado".to_string(), "1.67".to_string(), None),
            ]
        );
    }

    // The function is dropped when the connection is closed.
    assert_eq!(Arc::strong_count(&reads), 2);
    drop(conn);
    assert_eq!(Arc::strong_count(&reads), 1);
}

#[test]
fn virtual_table_columns() {
    let conn = memory();
    // A quoted column name, a TIMESTAMP WITH TIME ZONE for a DATE, and an
    // INTERVAL.
    let interval = Interval {
        fields: IntervalFields::DayToSecond,
        months: 0,
        microseconds: 90_061_000_000,
    };
    let ts = Timestamp {
        date: Date {
            year: 2026,
            month: 11,
            day: 20,
        },
        time: Time {
            hour: 12,
            minute: 0,
            second: 0,
            microsecond: 0,
            offset: Some(60),
        },
    };
    conn.create_virtual_table(
        "CREATE VIRTUAL TABLE t (\"a, b\" INTEGER, d DATE, e VARCHAR(10), f VARBINARY(10), \
         i INTERVAL DAY TO SECOND)",
        move |rows| {
            rows.add_row(params![
                1,
                Value::Timestamp(ts),
                "",
                Vec::<u8>::new(),
                interval
            ])
        },
    )
    .unwrap();
    let row = conn
        .query_row("SELECT * FROM t", (), |r| Ok(r.clone().into_values()))
        .unwrap();
    assert_eq!(
        row,
        [
            Value::Integer(1),
            Value::Date(Date {
                year: 2026,
                month: 11,
                day: 20
            }),
            Value::Text(String::new()),
            Value::Binary(vec![]),
            Value::Interval(interval),
        ]
    );
}

#[test]
fn virtual_table_errors() {
    let conn = memory();
    conn.create_virtual_table("CREATE VIRTUAL TABLE fails (x INTEGER)", |_| {
        Err(Error::sql("22012", "nothing to see"))
    })
    .unwrap();
    conn.create_virtual_table("CREATE VIRTUAL TABLE reader (x VARBINARY(10))", |rows| {
        rows.add_row(params![ReadParam::binary(&b"x"[..])])
    })
    .unwrap();
    conn.create_virtual_table("CREATE VIRTUAL TABLE panics (x INTEGER)", |_| {
        panic!("no rows")
    })
    .unwrap();
    // Too many values for the columns. The rows can't be added after that.
    conn.create_virtual_table("CREATE VIRTUAL TABLE wide (x INTEGER)", |rows| {
        assert!(rows.add_row(params![1, 2]).is_err());
        assert!(rows.add_row(params![1]).is_err());
        Ok(())
    })
    .unwrap();

    let err = value(&conn, "SELECT * FROM fails").unwrap_err();
    assert_eq!(err.sqlstate(), Some("22012"), "{err}");
    let err = value(&conn, "SELECT * FROM reader").unwrap_err();
    assert_eq!(err.sqlstate(), Some("38000"), "{err}");
    assert!(err.to_string().contains("reader"), "{err}");
    let err = value(&conn, "SELECT * FROM panics").unwrap_err();
    assert_eq!(err.sqlstate(), Some("38000"), "{err}");
    assert!(err.to_string().contains("no rows"), "{err}");
    assert!(value(&conn, "SELECT * FROM wide").is_err());
}
