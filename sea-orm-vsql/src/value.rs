// Conversions between SeaORM's values and vsql's.

use sea_orm::sea_query::OptionEnum;
use sea_orm::{DbErr, Value as SeaValue};
use vsql::{FromSql, Interval, ToSql, Type, Value};

/// A parameter.
pub(crate) fn to_vsql(value: SeaValue) -> Result<Value, DbErr> {
    match value {
        SeaValue::Bool(v) => sql(v),
        SeaValue::TinyInt(v) => sql(v),
        SeaValue::SmallInt(v) => sql(v),
        SeaValue::Int(v) => sql(v),
        SeaValue::BigInt(v) => sql(v),
        SeaValue::TinyUnsigned(v) => sql(v),
        SeaValue::SmallUnsigned(v) => sql(v),
        SeaValue::Unsigned(v) => sql(v),
        SeaValue::BigUnsigned(v) => sql(v),
        SeaValue::Float(v) => sql(v),
        SeaValue::Double(v) => sql(v),
        SeaValue::String(v) => sql(v),
        SeaValue::Char(v) => sql(v.map(String::from)),
        SeaValue::Enum(OptionEnum::Some(v)) => sql(Some(v.value.as_ref())),
        SeaValue::Enum(OptionEnum::None(_)) => Ok(Value::Null),
        SeaValue::Bytes(v) => sql(v),
        #[cfg(feature = "chrono")]
        SeaValue::ChronoDate(v) => sql(v),
        #[cfg(feature = "chrono")]
        SeaValue::ChronoTime(v) => sql(v),
        #[cfg(feature = "chrono")]
        SeaValue::ChronoDateTime(v) => sql(v),
        #[cfg(feature = "chrono")]
        SeaValue::ChronoDateTimeUtc(v) => sql(v),
        #[cfg(feature = "chrono")]
        SeaValue::ChronoDateTimeLocal(v) => sql(v.map(|v| v.fixed_offset())),
        #[cfg(feature = "chrono")]
        SeaValue::ChronoDateTimeWithTimeZone(v) => sql(v),
        #[cfg(feature = "time")]
        SeaValue::TimeDate(v) => sql(v),
        #[cfg(feature = "time")]
        SeaValue::TimeTime(v) => sql(v),
        #[cfg(feature = "time")]
        SeaValue::TimeDateTime(v) => sql(v),
        #[cfg(feature = "time")]
        SeaValue::TimeDateTimeWithTimeZone(v) => sql(v),
        #[cfg(feature = "rust_decimal")]
        SeaValue::Decimal(v) => sql(v),
        // The variants of other sea-query features.
        #[allow(unreachable_patterns)]
        v => Err(DbErr::Type(format!("vsql doesn't support the value {v:?}"))),
    }
}

fn sql<T: ToSql>(value: Option<T>) -> Result<Value, DbErr> {
    value.to_sql().map_err(|e| DbErr::Type(e.to_string()))
}

/// A value of a column of the type.
pub(crate) fn to_sea(ty: Type, value: Value) -> Result<SeaValue, DbErr> {
    Ok(match value {
        Value::Null => null(ty),
        Value::Boolean(v) => SeaValue::Bool(Some(v)),
        Value::Integer(v) => match ty {
            Type::SmallInt => SeaValue::SmallInt(Some(v as i16)),
            Type::Integer => SeaValue::Int(Some(v as i32)),
            _ => SeaValue::BigInt(Some(v)),
        },
        Value::Double(v) => match ty {
            Type::Real => SeaValue::Float(Some(v as f32)),
            _ => SeaValue::Double(Some(v)),
        },
        Value::Numeric(_) | Value::DecFloat(_) => decimal(&value)?,
        Value::Text(v) => SeaValue::String(Some(v)),
        Value::Binary(v) => SeaValue::Bytes(Some(v)),
        Value::Date(_) => date(&value)?,
        Value::Time(v) if v.offset.is_some() => SeaValue::String(Some(v.to_string())),
        Value::Time(_) => time(&value)?,
        Value::Timestamp(v) if v.time.offset.is_some() => timestamp_tz(&value)?,
        Value::Timestamp(_) => timestamp(&value)?,
        // An INTERVAL (or a type that's newer than this crate).
        _ => SeaValue::String(Some(get::<Interval>(&value)?.to_string())),
    })
}

fn get<T: FromSql>(value: &Value) -> Result<T, DbErr> {
    T::from_sql(value).map_err(|e| DbErr::Type(e.to_string()))
}

/// The NULL of a column of the type.
fn null(ty: Type) -> SeaValue {
    match ty {
        Type::SmallInt => SeaValue::SmallInt(None),
        Type::Integer => SeaValue::Int(None),
        Type::BigInt => SeaValue::BigInt(None),
        Type::Real => SeaValue::Float(None),
        Type::DoublePrecision => SeaValue::Double(None),
        Type::Decimal | Type::Numeric | Type::DecFloat => decimal_null(),
        Type::Binary | Type::BinaryVarying | Type::BinaryLargeObject => SeaValue::Bytes(None),
        Type::Date => date_null(),
        Type::Time => time_null(),
        Type::Timestamp => timestamp_null(),
        Type::TimestampWithTimeZone => timestamp_tz_null(),
        _ => SeaValue::String(None),
    }
}

#[cfg(feature = "rust_decimal")]
fn decimal(value: &Value) -> Result<SeaValue, DbErr> {
    Ok(SeaValue::Decimal(Some(get(value)?)))
}

#[cfg(feature = "rust_decimal")]
fn decimal_null() -> SeaValue {
    SeaValue::Decimal(None)
}

#[cfg(not(feature = "rust_decimal"))]
fn decimal(value: &Value) -> Result<SeaValue, DbErr> {
    Ok(SeaValue::String(Some(get(value)?)))
}

#[cfg(not(feature = "rust_decimal"))]
fn decimal_null() -> SeaValue {
    SeaValue::String(None)
}

#[cfg(feature = "chrono")]
mod datetime {
    use super::*;
    use sea_orm::prelude::{ChronoDate, ChronoDateTime, ChronoDateTimeWithTimeZone, ChronoTime};

    pub(super) fn date(value: &Value) -> Result<SeaValue, DbErr> {
        Ok(SeaValue::ChronoDate(Some(get::<ChronoDate>(value)?)))
    }

    pub(super) fn time(value: &Value) -> Result<SeaValue, DbErr> {
        Ok(SeaValue::ChronoTime(Some(get::<ChronoTime>(value)?)))
    }

    pub(super) fn timestamp(value: &Value) -> Result<SeaValue, DbErr> {
        let v = get::<ChronoDateTime>(value)?;
        Ok(SeaValue::ChronoDateTime(Some(v)))
    }

    pub(super) fn timestamp_tz(value: &Value) -> Result<SeaValue, DbErr> {
        let v = get::<ChronoDateTimeWithTimeZone>(value)?;
        Ok(SeaValue::ChronoDateTimeWithTimeZone(Some(v)))
    }

    pub(super) fn date_null() -> SeaValue {
        SeaValue::ChronoDate(None)
    }

    pub(super) fn time_null() -> SeaValue {
        SeaValue::ChronoTime(None)
    }

    pub(super) fn timestamp_null() -> SeaValue {
        SeaValue::ChronoDateTime(None)
    }

    pub(super) fn timestamp_tz_null() -> SeaValue {
        SeaValue::ChronoDateTimeWithTimeZone(None)
    }
}

#[cfg(all(feature = "time", not(feature = "chrono")))]
mod datetime {
    use super::*;
    use sea_orm::prelude::{TimeDate, TimeDateTime, TimeDateTimeWithTimeZone, TimeTime};

    pub(super) fn date(value: &Value) -> Result<SeaValue, DbErr> {
        Ok(SeaValue::TimeDate(Some(get::<TimeDate>(value)?)))
    }

    pub(super) fn time(value: &Value) -> Result<SeaValue, DbErr> {
        Ok(SeaValue::TimeTime(Some(get::<TimeTime>(value)?)))
    }

    pub(super) fn timestamp(value: &Value) -> Result<SeaValue, DbErr> {
        Ok(SeaValue::TimeDateTime(Some(get::<TimeDateTime>(value)?)))
    }

    pub(super) fn timestamp_tz(value: &Value) -> Result<SeaValue, DbErr> {
        let v = get::<TimeDateTimeWithTimeZone>(value)?;
        Ok(SeaValue::TimeDateTimeWithTimeZone(Some(v)))
    }

    pub(super) fn date_null() -> SeaValue {
        SeaValue::TimeDate(None)
    }

    pub(super) fn time_null() -> SeaValue {
        SeaValue::TimeTime(None)
    }

    pub(super) fn timestamp_null() -> SeaValue {
        SeaValue::TimeDateTime(None)
    }

    pub(super) fn timestamp_tz_null() -> SeaValue {
        SeaValue::TimeDateTimeWithTimeZone(None)
    }
}

// Without chrono or time, dates and times are strings.
#[cfg(not(any(feature = "chrono", feature = "time")))]
mod datetime {
    use super::*;

    pub(super) fn string(value: &Value) -> Result<SeaValue, DbErr> {
        Ok(SeaValue::String(Some(match value {
            Value::Date(v) => v.to_string(),
            Value::Time(v) => v.to_string(),
            Value::Timestamp(v) => v.to_string(),
            _ => unreachable!(),
        })))
    }

    pub(super) use string as date;
    pub(super) use string as time;
    pub(super) use string as timestamp;
    pub(super) use string as timestamp_tz;

    pub(super) fn date_null() -> SeaValue {
        SeaValue::String(None)
    }

    pub(super) use date_null as time_null;
    pub(super) use date_null as timestamp_null;
    pub(super) use date_null as timestamp_tz_null;
}

use datetime::*;
