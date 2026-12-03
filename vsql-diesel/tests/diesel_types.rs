use diesel::connection::SimpleConnection;
use diesel::prelude::*;
use diesel::sql_types::{Date, Interval, Text, Time, Timestamp};
use vsql_diesel::sql_types::Timestamptz;
use vsql_diesel::{Vsql, VsqlConnection};

diesel::table! {
    values (id) {
        id -> Integer,
        b -> Bool,
        s -> SmallInt,
        i -> Integer,
        l -> BigInt,
        f -> Float,
        d -> Double,
        t -> Text,
        bin -> Binary,
    }
}

#[derive(Queryable, Selectable, Insertable, Debug, PartialEq, Clone)]
#[diesel(table_name = values)]
#[diesel(check_for_backend(Vsql))]
struct Values {
    id: i32,
    b: bool,
    s: i16,
    i: i32,
    l: i64,
    f: f32,
    d: f64,
    t: String,
    bin: Vec<u8>,
}

fn connect() -> VsqlConnection {
    let mut conn = VsqlConnection::establish(":memory:").unwrap();
    conn.batch_execute(
        "CREATE TABLE \"VALUES\" (id INTEGER, b BOOLEAN, s SMALLINT, i INTEGER, l BIGINT, f REAL, d DOUBLE PRECISION, t VARCHAR(100), bin VARBINARY(100));
         CREATE TABLE times (d DATE, t TIME(6), ts TIMESTAMP(6), tz TIMESTAMP(6) WITH TIME ZONE, iv INTERVAL DAY TO SECOND(6))",
    )
    .unwrap();
    conn
}

#[test]
fn standard_types() {
    let conn = &mut connect();
    let v = Values {
        id: 1,
        b: true,
        s: -3,
        i: 123_456,
        l: 1 << 40,
        f: 1.5,
        d: -2.25,
        t: "héllo".to_string(),
        bin: vec![0, 1, 255],
    };
    diesel::insert_into(values::table)
        .values(&v)
        .execute(conn)
        .unwrap();
    let got = values::table
        .select(Values::as_select())
        .first(conn)
        .unwrap();
    assert_eq!(got, v);

    let found: i32 = values::table
        .select(values::id)
        .filter(values::bin.eq(&[0u8, 1, 255][..]))
        .filter(values::t.eq("héllo"))
        .first(conn)
        .unwrap();
    assert_eq!(found, 1);

    // A NUMERIC is text.
    let n: String = diesel::select(diesel::dsl::sql::<Text>("CAST(1.5 AS NUMERIC(3, 1))"))
        .get_result(conn)
        .unwrap();
    assert_eq!(n, "1.5");

    // A JSON is its JSON text, and the JSON null is "null".
    let json: (String, String, Option<String>) = diesel::select((
        diesel::dsl::sql::<Text>("JSON('{\"a\": [1, 2]}')"),
        diesel::dsl::sql::<Text>("JSON('null')"),
        diesel::dsl::sql::<diesel::sql_types::Nullable<Text>>("CAST(NULL AS JSON)"),
    ))
    .get_result(conn)
    .unwrap();
    assert_eq!(
        json,
        ("{\"a\":[1,2]}".to_string(), "null".to_string(), None)
    );

    // The wrong type.
    assert!(diesel::select(diesel::dsl::sql::<Text>("1"))
        .get_result::<String>(conn)
        .is_err());
    assert!(
        diesel::select(diesel::dsl::sql::<diesel::sql_types::Binary>("1"))
            .get_result::<Vec<u8>>(conn)
            .is_err()
    );
    assert!(
        diesel::select(diesel::dsl::sql::<diesel::sql_types::Integer>("'a'"))
            .get_result::<i32>(conn)
            .is_err()
    );
}

#[test]
fn vsql_date_and_time_types() {
    let conn = &mut connect();
    let date = vsql::Date {
        year: 2024,
        month: 2,
        day: 29,
    };
    let time = vsql::Time {
        hour: 13,
        minute: 14,
        second: 15,
        microsecond: 16,
        offset: None,
    };
    let ts = vsql::Timestamp { date, time };
    let tz = vsql::Timestamp {
        date,
        time: vsql::Time {
            offset: Some(330),
            ..time
        },
    };
    let interval = std::time::Duration::from_secs(90);
    diesel::sql_query("INSERT INTO times (d, t, ts, tz, iv) VALUES (?, ?, ?, ?, ?)")
        .bind::<Date, _>(date)
        .bind::<Time, _>(time)
        .bind::<Timestamp, _>(ts)
        .bind::<Timestamptz, _>(tz)
        .bind::<Interval, _>(interval)
        .execute(conn)
        .unwrap();

    type Row = (
        vsql::Date,
        vsql::Time,
        vsql::Timestamp,
        vsql::Timestamp,
        vsql::Interval,
        std::time::Duration,
    );
    let got: Row = diesel::select((
        diesel::dsl::sql::<Date>("(SELECT d FROM times)"),
        diesel::dsl::sql::<Time>("(SELECT t FROM times)"),
        diesel::dsl::sql::<Timestamp>("(SELECT ts FROM times)"),
        diesel::dsl::sql::<Timestamptz>("(SELECT tz FROM times)"),
        diesel::dsl::sql::<Interval>("(SELECT iv FROM times)"),
        diesel::dsl::sql::<Interval>("(SELECT iv FROM times)"),
    ))
    .get_result(conn)
    .unwrap();
    assert_eq!((got.0, got.1, got.2, got.3), (date, time, ts, tz));
    assert_eq!(got.4.microseconds, 90_000_000);
    assert_eq!(got.5, interval);
}

#[cfg(feature = "chrono")]
#[test]
fn chrono_types() {
    use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Utc};

    diesel::table! {
        use diesel::sql_types::*;
        use vsql_diesel::sql_types::Timestamptz;

        times (d) {
            d -> Date,
            t -> Time,
            ts -> Timestamp,
            tz -> Timestamptz,
            iv -> Interval,
        }
    }

    let conn = &mut connect();
    let d = NaiveDate::from_ymd_opt(2024, 2, 29).unwrap();
    let t = NaiveTime::from_hms_micro_opt(1, 2, 3, 4).unwrap();
    let ts = NaiveDateTime::new(d, t);
    let utc: DateTime<Utc> = ts.and_utc();
    let iv = TimeDelta::seconds(90);
    diesel::insert_into(times::table)
        .values((
            times::d.eq(d),
            times::t.eq(t),
            times::ts.eq(ts),
            times::iv.eq(iv),
        ))
        .execute(conn)
        .unwrap();
    diesel::sql_query("UPDATE times SET tz = ?")
        .bind::<Timestamptz, _>(utc)
        .execute(conn)
        .unwrap();

    let got: (
        NaiveDate,
        NaiveTime,
        NaiveDateTime,
        DateTime<Utc>,
        DateTime<FixedOffset>,
        TimeDelta,
    ) = times::table
        .select((
            times::d,
            times::t,
            times::ts,
            times::tz,
            times::tz,
            times::iv,
        ))
        .filter(times::d.eq(d))
        .first(conn)
        .unwrap();
    assert_eq!(got, (d, t, ts, utc, utc.fixed_offset(), iv));

    diesel::sql_query("UPDATE times SET tz = ?")
        .bind::<Timestamptz, _>(utc.fixed_offset())
        .execute(conn)
        .unwrap();
}

#[cfg(feature = "time")]
#[test]
fn time_types() {
    use time::macros::{date, datetime, time};
    use time::{Date as TDate, OffsetDateTime, PrimitiveDateTime, Time as TTime};

    diesel::table! {
        use diesel::sql_types::*;
        use vsql_diesel::sql_types::Timestamptz;

        times (d) {
            d -> Date,
            t -> Time,
            ts -> Timestamp,
            tz -> Timestamptz,
        }
    }

    let conn = &mut connect();
    let d = date!(2024 - 02 - 29);
    let t = time!(1:02:03.000004);
    let ts = datetime!(2024-02-29 1:02:03.000004);
    let tz = datetime!(2024-02-29 1:02:03.000004 +5:30);
    diesel::insert_into(times::table)
        .values((times::d.eq(d), times::t.eq(t), times::ts.eq(ts)))
        .execute(conn)
        .unwrap();
    diesel::sql_query("UPDATE times SET tz = ?")
        .bind::<Timestamptz, _>(tz)
        .execute(conn)
        .unwrap();

    let got: (TDate, TTime, PrimitiveDateTime, OffsetDateTime) = times::table
        .select((times::d, times::t, times::ts, times::tz))
        .first(conn)
        .unwrap();
    assert_eq!(got, (d, t, ts, tz));
}

#[cfg(feature = "numeric")]
#[test]
fn numeric_type() {
    use std::str::FromStr;

    use bigdecimal::BigDecimal;
    use diesel::sql_types::Numeric;

    diesel::table! {
        prices (p) {
            p -> Numeric,
        }
    }

    let conn = &mut connect();
    conn.batch_execute("CREATE TABLE prices (p NUMERIC(10, 3))")
        .unwrap();
    let p = BigDecimal::from_str("-12.345").unwrap();
    diesel::insert_into(prices::table)
        .values(prices::p.eq(&p))
        .execute(conn)
        .unwrap();
    let got: BigDecimal = prices::table.select(prices::p).first(conn).unwrap();
    assert_eq!(got, p);

    let got: BigDecimal = diesel::select(diesel::dsl::sql::<Numeric>("CAST(7 AS BIGINT)"))
        .get_result(conn)
        .unwrap();
    assert_eq!(got, BigDecimal::from(7));
    let got: BigDecimal = diesel::select(diesel::dsl::sql::<Numeric>("CAST(1.5 AS DECFLOAT)"))
        .get_result(conn)
        .unwrap();
    assert_eq!(got, BigDecimal::from_str("1.5").unwrap());
    assert!(diesel::select(diesel::dsl::sql::<Numeric>("'a'"))
        .get_result::<BigDecimal>(conn)
        .is_err());
}
