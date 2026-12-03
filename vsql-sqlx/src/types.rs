// Values, and the Rust types that are parameters (Encode) and columns
// (Decode). The conversions are vsql's (ToSql and FromSql).

use std::borrow::Cow;
use std::fmt;
use std::time::Duration;

use sqlx_core::arguments::Arguments;
use sqlx_core::decode::Decode;
use sqlx_core::encode::{Encode, IsNull};
use sqlx_core::error::BoxDynError;
use sqlx_core::type_info::TypeInfo;
use sqlx_core::types::Type;
use sqlx_core::value::{Value, ValueRef};
use vsql::types::FromSqlError;
use vsql::{FromSql, ToSql, Type as SqlType};

use crate::Vsql;

/// The SQL type of a column (a [`vsql::Type`]), or of a Rust type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VsqlTypeInfo(pub(crate) Option<SqlType>);

impl VsqlTypeInfo {
    /// The SQL type, or None for the type of a [`vsql::Value`] (which can be
    /// any type).
    pub fn ty(&self) -> Option<SqlType> {
        self.0
    }
}

impl fmt::Display for VsqlTypeInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl TypeInfo for VsqlTypeInfo {
    fn is_null(&self) -> bool {
        self.0.is_none()
    }

    /// The SQL name of the type, such as `"CHARACTER VARYING"`, or `"NULL"`.
    fn name(&self) -> &str {
        self.0.map_or("NULL", |ty| ty.name())
    }
}

/// A value of a column, see [`VsqlValueRef`].
#[derive(Debug, Clone)]
pub struct VsqlValue {
    value: vsql::Value,
    type_info: VsqlTypeInfo,
}

impl VsqlValue {
    /// The value.
    pub fn value(&self) -> &vsql::Value {
        &self.value
    }
}

impl Value for VsqlValue {
    type Database = Vsql;

    fn as_ref(&self) -> VsqlValueRef<'_> {
        VsqlValueRef::new(&self.value, &self.type_info)
    }

    fn type_info(&self) -> Cow<'_, VsqlTypeInfo> {
        Cow::Borrowed(&self.type_info)
    }

    fn is_null(&self) -> bool {
        self.value == vsql::Value::Null
    }
}

/// A value of a row's column, with the column's type.
#[derive(Debug, Clone, Copy)]
pub struct VsqlValueRef<'r> {
    value: &'r vsql::Value,
    type_info: &'r VsqlTypeInfo,
}

impl<'r> VsqlValueRef<'r> {
    pub(crate) fn new(value: &'r vsql::Value, type_info: &'r VsqlTypeInfo) -> VsqlValueRef<'r> {
        VsqlValueRef { value, type_info }
    }

    /// The value.
    pub fn value(&self) -> &'r vsql::Value {
        self.value
    }
}

impl<'r> ValueRef<'r> for VsqlValueRef<'r> {
    type Database = Vsql;

    fn to_owned(&self) -> VsqlValue {
        VsqlValue {
            value: self.value.clone(),
            type_info: self.type_info.clone(),
        }
    }

    fn type_info(&self) -> Cow<'_, VsqlTypeInfo> {
        Cow::Borrowed(self.type_info)
    }

    fn is_null(&self) -> bool {
        *self.value == vsql::Value::Null
    }
}

/// The parameters of a query (see `Query::bind`).
#[derive(Debug, Default, Clone)]
pub struct VsqlArguments {
    pub(crate) values: Vec<vsql::Value>,
}

impl Arguments for VsqlArguments {
    type Database = Vsql;

    fn reserve(&mut self, additional: usize, _size: usize) {
        self.values.reserve(additional);
    }

    fn add<'t, T>(&mut self, value: T) -> Result<(), BoxDynError>
    where
        T: Encode<'t, Vsql> + Type<Vsql>,
    {
        let len = self.values.len();
        let result = value.encode(&mut self.values);
        // A NULL (such as None, which encodes nothing) is one NULL, and a
        // value that fails encodes nothing.
        if !matches!(result, Ok(IsNull::No)) {
            self.values.truncate(len);
        }
        if let Ok(IsNull::Yes) = result {
            self.values.push(vsql::Value::Null);
        }

        result.map(|_| ())
    }

    fn len(&self) -> usize {
        self.values.len()
    }
}

fn encode<T: ToSql + ?Sized>(value: &T, buf: &mut Vec<vsql::Value>) -> Result<IsNull, BoxDynError> {
    let value = value.to_sql()?;
    let is_null = value == vsql::Value::Null;
    buf.push(value);

    Ok(if is_null { IsNull::Yes } else { IsNull::No })
}

// The column types of each kind of Rust type, as patterns.
macro_rules! integer {
    () => {
        SqlType::SmallInt
            | SqlType::Integer
            | SqlType::BigInt
            | SqlType::Decimal
            | SqlType::Numeric
            | SqlType::DecFloat
    };
}

macro_rules! text {
    () => {
        SqlType::Character
            | SqlType::CharacterVarying
            | SqlType::CharacterLargeObject
            | SqlType::Json
            | SqlType::Decimal
            | SqlType::Numeric
            | SqlType::DecFloat
    };
}

macro_rules! binary {
    () => {
        SqlType::Binary | SqlType::BinaryVarying | SqlType::BinaryLargeObject
    };
}

/// The SQL type of a Rust type, and the column types that it can be decoded
/// from (in the same way as vsql's FromSql).
macro_rules! types {
    ($($t:ty => $ty:expr, $compatible:pat),* $(,)?) => {$(
        impl Type<Vsql> for $t {
            fn type_info() -> VsqlTypeInfo {
                VsqlTypeInfo(Some($ty))
            }

            fn compatible(ty: &VsqlTypeInfo) -> bool {
                matches!(ty.0, Some($compatible))
            }
        }
    )*};
}

/// Encode and Decode with vsql's ToSql and FromSql.
macro_rules! encode_decode {
    ($($t:ty),* $(,)?) => {$(
        impl<'q> Encode<'q, Vsql> for $t {
            fn encode_by_ref(&self, buf: &mut Vec<vsql::Value>) -> Result<IsNull, BoxDynError> {
                encode(self, buf)
            }
        }

        impl<'r> Decode<'r, Vsql> for $t {
            fn decode(value: VsqlValueRef<'r>) -> Result<Self, BoxDynError> {
                Ok(<$t as FromSql>::from_sql(value.value)?)
            }
        }
    )*};
}

types! {
    bool => SqlType::Boolean, SqlType::Boolean,
    i8 => SqlType::SmallInt, integer!(),
    i16 => SqlType::SmallInt, integer!(),
    i32 => SqlType::Integer, integer!(),
    i64 => SqlType::BigInt, integer!(),
    u8 => SqlType::SmallInt, integer!(),
    u16 => SqlType::Integer, integer!(),
    u32 => SqlType::BigInt, integer!(),
    u64 => SqlType::Numeric, integer!(),
    f32 => SqlType::Real, SqlType::Real | SqlType::DoublePrecision | integer!(),
    f64 => SqlType::DoublePrecision, SqlType::Real | SqlType::DoublePrecision | integer!(),
    str => SqlType::CharacterVarying, text!(),
    String => SqlType::CharacterVarying, text!(),
    [u8] => SqlType::BinaryVarying, binary!(),
    Vec<u8> => SqlType::BinaryVarying, binary!(),
    vsql::Date => SqlType::Date, SqlType::Date,
    vsql::Time => SqlType::Time, SqlType::Time | SqlType::TimeWithTimeZone,
    vsql::Timestamp => SqlType::Timestamp, SqlType::Timestamp | SqlType::TimestampWithTimeZone,
    vsql::Interval => DAY_TO_SECOND, SqlType::Interval(_),
    Duration => DAY_TO_SECOND, SqlType::Interval(_),
}

encode_decode!(
    bool,
    i8,
    i16,
    i32,
    i64,
    u8,
    u16,
    u32,
    u64,
    f32,
    f64,
    String,
    Vec<u8>,
    vsql::Date,
    vsql::Time,
    vsql::Timestamp,
    vsql::Interval,
    Duration,
    vsql::Value,
);

const DAY_TO_SECOND: SqlType = SqlType::Interval(vsql::IntervalFields::DayToSecond);

/// A [`vsql::Value`] is any type, as a parameter and a column.
impl Type<Vsql> for vsql::Value {
    fn type_info() -> VsqlTypeInfo {
        VsqlTypeInfo(None)
    }

    fn compatible(_: &VsqlTypeInfo) -> bool {
        true
    }
}

impl<'q> Encode<'q, Vsql> for &'q str {
    fn encode_by_ref(&self, buf: &mut Vec<vsql::Value>) -> Result<IsNull, BoxDynError> {
        encode(self, buf)
    }
}

impl<'q> Encode<'q, Vsql> for &'q [u8] {
    fn encode_by_ref(&self, buf: &mut Vec<vsql::Value>) -> Result<IsNull, BoxDynError> {
        encode(self, buf)
    }
}

/// A CHARACTER, CHARACTER VARYING or CHARACTER LARGE OBJECT, or a DECIMAL,
/// NUMERIC or DECFLOAT, borrowed from the row.
impl<'r> Decode<'r, Vsql> for &'r str {
    fn decode(value: VsqlValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.value {
            vsql::Value::Text(s) | vsql::Value::Numeric(s) | vsql::Value::DecFloat(s) => Ok(s),
            _ => Err(FromSqlError::InvalidType.into()),
        }
    }
}

/// A BINARY, BINARY VARYING or BINARY LARGE OBJECT, borrowed from the row.
impl<'r> Decode<'r, Vsql> for &'r [u8] {
    fn decode(value: VsqlValueRef<'r>) -> Result<Self, BoxDynError> {
        match value.value {
            vsql::Value::Binary(b) => Ok(b),
            _ => Err(FromSqlError::InvalidType.into()),
        }
    }
}

#[cfg(feature = "chrono")]
mod with_chrono {
    use super::*;
    use chrono::{
        DateTime, FixedOffset, Months, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Utc,
    };

    types! {
        NaiveDate => SqlType::Date, SqlType::Date,
        NaiveTime => SqlType::Time, SqlType::Time,
        NaiveDateTime => SqlType::Timestamp, SqlType::Timestamp,
        DateTime<FixedOffset> => SqlType::TimestampWithTimeZone, SqlType::TimestampWithTimeZone,
        DateTime<Utc> => SqlType::TimestampWithTimeZone, SqlType::TimestampWithTimeZone,
        TimeDelta => DAY_TO_SECOND, SqlType::Interval(_),
        Months => SqlType::Interval(vsql::IntervalFields::YearToMonth), SqlType::Interval(_),
    }

    encode_decode!(
        NaiveDate,
        NaiveTime,
        NaiveDateTime,
        DateTime<FixedOffset>,
        DateTime<Utc>,
        TimeDelta,
        Months,
    );
}

#[cfg(feature = "time")]
mod with_time {
    use super::*;
    use time::{Date, OffsetDateTime, PrimitiveDateTime, Time};

    types! {
        Date => SqlType::Date, SqlType::Date,
        Time => SqlType::Time, SqlType::Time,
        PrimitiveDateTime => SqlType::Timestamp, SqlType::Timestamp,
        OffsetDateTime => SqlType::TimestampWithTimeZone, SqlType::TimestampWithTimeZone,
        time::Duration => DAY_TO_SECOND, SqlType::Interval(_),
    }

    encode_decode!(
        Date,
        Time,
        PrimitiveDateTime,
        OffsetDateTime,
        time::Duration
    );
}

#[cfg(feature = "rust_decimal")]
mod with_rust_decimal {
    use super::*;
    use rust_decimal::Decimal;

    types! {
        Decimal => SqlType::Numeric, integer!(),
    }

    encode_decode!(Decimal);
}
