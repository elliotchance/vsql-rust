//! The SQL types of the [`Vsql`] backend, and their Rust types.

use diesel::deserialize::{self, FromSql, FromSqlRef, Queryable};
use diesel::serialize::{self, IsNull, Output, ToSql};
use diesel::sql_types::{
    BigInt, Binary, Bool, Date, Double, Float, HasSqlType, Integer, Interval, SmallInt, Text, Time,
    Timestamp,
};
use vsql::Value;

use crate::backend::{Vsql, VsqlType};
use crate::sql_types::Timestamptz;

macro_rules! has_sql_type {
    ($($sql:ty => $ty:ident,)*) => {$(
        impl HasSqlType<$sql> for Vsql {
            fn metadata(_: &mut ()) -> VsqlType {
                VsqlType::$ty
            }
        }
    )*};
}

has_sql_type! {
    Bool => Boolean,
    SmallInt => SmallInt,
    Integer => Integer,
    BigInt => BigInt,
    Float => Real,
    Double => DoublePrecision,
    Text => Text,
    Binary => Binary,
    Date => Date,
    Time => Time,
    Timestamp => Timestamp,
    Timestamptz => TimestampWithTimeZone,
    Interval => Interval,
}

#[cfg(feature = "numeric")]
has_sql_type! {
    diesel::sql_types::Numeric => Numeric,
}

/// ToSql and FromSql through the vsql crate's conversions.
macro_rules! through_vsql {
    ($($sql:ty => $($rust:ty),+;)*) => {$($(
        impl ToSql<$sql, Vsql> for $rust {
            fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Vsql>) -> serialize::Result {
                out.set_value(vsql::ToSql::to_sql(self)?);
                Ok(IsNull::No)
            }
        }

        impl FromSql<$sql, Vsql> for $rust {
            fn from_sql(value: &Value) -> deserialize::Result<Self> {
                Ok(vsql::FromSql::from_sql(value)?)
            }
        }
    )+)*};
}

/// Queryable for a Rust type that diesel doesn't make a FromSqlRow.
macro_rules! queryable {
    ($($sql:ty => $($rust:ty),+;)*) => {$($(
        impl Queryable<$sql, Vsql> for $rust {
            type Row = Self;

            fn build(row: Self) -> deserialize::Result<Self> {
                Ok(row)
            }
        }
    )+)*};
}

through_vsql! {
    Bool => bool;
    SmallInt => i16;
    Integer => i32;
    BigInt => i64;
    Float => f32;
    Double => f64;
    Date => vsql::Date;
    Time => vsql::Time;
    Timestamp => vsql::Timestamp;
    Timestamptz => vsql::Timestamp;
    Interval => vsql::Interval, std::time::Duration;
}

queryable! {
    Date => vsql::Date;
    Time => vsql::Time;
    Timestamp => vsql::Timestamp;
    Timestamptz => vsql::Timestamp;
    Interval => vsql::Interval, std::time::Duration;
}

impl ToSql<Text, Vsql> for str {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Vsql>) -> serialize::Result {
        out.set_value(Value::Text(self.to_string()));
        Ok(IsNull::No)
    }
}

impl<'a> FromSqlRef<'a, Text, Vsql> for &'a str {
    /// A CHARACTER, CHARACTER VARYING or CHARACTER LARGE OBJECT, or a DECIMAL,
    /// NUMERIC or DECFLOAT.
    fn from_sql(value: &'a mut &Value) -> deserialize::Result<Self> {
        match value {
            Value::Text(s) | Value::Numeric(s) | Value::DecFloat(s) => Ok(s),
            _ => Err(vsql::types::FromSqlError::InvalidType.into()),
        }
    }
}

impl ToSql<Binary, Vsql> for [u8] {
    fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Vsql>) -> serialize::Result {
        out.set_value(Value::Binary(self.to_vec()));
        Ok(IsNull::No)
    }
}

impl<'a> FromSqlRef<'a, Binary, Vsql> for &'a [u8] {
    fn from_sql(value: &'a mut &Value) -> deserialize::Result<Self> {
        match value {
            Value::Binary(b) => Ok(b),
            _ => Err(vsql::types::FromSqlError::InvalidType.into()),
        }
    }
}

#[cfg(feature = "chrono")]
mod with_chrono {
    use chrono::{DateTime, FixedOffset, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Utc};

    use super::*;

    through_vsql! {
        Date => NaiveDate;
        Time => NaiveTime;
        Timestamp => NaiveDateTime;
        Timestamptz => DateTime<Utc>, DateTime<FixedOffset>;
        Interval => TimeDelta;
    }
}

#[cfg(feature = "time")]
mod with_time {
    use time::{Date as TimeDate, OffsetDateTime, PrimitiveDateTime, Time as TimeTime};

    use super::*;

    through_vsql! {
        Date => TimeDate;
        Time => TimeTime;
        Timestamp => PrimitiveDateTime;
        Timestamptz => OffsetDateTime;
    }
}

#[cfg(feature = "numeric")]
mod with_numeric {
    use std::str::FromStr;

    use bigdecimal::BigDecimal;
    use diesel::sql_types::Numeric;

    use super::*;

    /// A NUMERIC.
    impl ToSql<Numeric, Vsql> for BigDecimal {
        fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Vsql>) -> serialize::Result {
            out.set_value(Value::Numeric(self.to_plain_string()));
            Ok(IsNull::No)
        }
    }

    /// A DECIMAL, NUMERIC or DECFLOAT, or an integer.
    impl FromSql<Numeric, Vsql> for BigDecimal {
        fn from_sql(value: &Value) -> deserialize::Result<Self> {
            match value {
                Value::Numeric(s) | Value::DecFloat(s) => Ok(BigDecimal::from_str(s)?),
                Value::Integer(i) => Ok(BigDecimal::from(*i)),
                _ => Err(vsql::types::FromSqlError::InvalidType.into()),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use diesel::query_builder::BindCollector;

    use super::*;
    use crate::backend::VsqlBindCollector;

    #[test]
    fn metadata() {
        fn metadata<T>() -> VsqlType
        where
            Vsql: HasSqlType<T>,
        {
            <Vsql as HasSqlType<T>>::metadata(&mut ())
        }

        assert_eq!(metadata::<Bool>(), VsqlType::Boolean);
        assert_eq!(metadata::<SmallInt>(), VsqlType::SmallInt);
        assert_eq!(metadata::<Integer>(), VsqlType::Integer);
        assert_eq!(metadata::<BigInt>(), VsqlType::BigInt);
        assert_eq!(metadata::<Float>(), VsqlType::Real);
        assert_eq!(metadata::<Double>(), VsqlType::DoublePrecision);
        assert_eq!(metadata::<Text>(), VsqlType::Text);
        assert_eq!(metadata::<Binary>(), VsqlType::Binary);
        assert_eq!(metadata::<Date>(), VsqlType::Date);
        assert_eq!(metadata::<Time>(), VsqlType::Time);
        assert_eq!(metadata::<Timestamp>(), VsqlType::Timestamp);
        assert_eq!(metadata::<Timestamptz>(), VsqlType::TimestampWithTimeZone);
        assert_eq!(metadata::<Interval>(), VsqlType::Interval);
        #[cfg(feature = "numeric")]
        assert_eq!(metadata::<diesel::sql_types::Numeric>(), VsqlType::Numeric);
    }

    #[test]
    fn null_value() {
        let mut collector = VsqlBindCollector::default();
        collector.push_null_value(VsqlType::Integer).unwrap();
        assert_eq!(collector.binds, [Value::Null]);
    }
}
