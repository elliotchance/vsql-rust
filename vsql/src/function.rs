// Custom functions (Connection::create_function) and virtual tables
// (Connection::create_virtual_table), which libvsql calls back on the thread
// of the statement that uses them.

use std::any::Any;
use std::ffi::CString;
use std::panic::{self, AssertUnwindSafe};

use vsql_sys::*;

use crate::error::{Error, Result};
use crate::params::{Arg, Params};
use crate::raw::{self, ParamValue};
use crate::types::{Date, FromSql, IntervalFields, Kind, Time, Timestamp, ToSql, Type, Value};

/// The arguments of a call to a custom function, see
/// [`Connection::create_function`](crate::Connection::create_function).
#[derive(Debug)]
pub struct Arguments {
    values: Vec<Value>,
    params: Vec<Parameter>,
}

impl Arguments {
    /// The number of arguments.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    /// Whether the function has no parameters.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// Argument `index` (from 0) converted to `T`. A NULL argument is an
    /// error unless `T` is an `Option`.
    pub fn get<T: FromSql>(&self, index: usize) -> Result<T> {
        let value = self.get_ref(index)?;
        T::from_sql(value).map_err(|source| {
            let param = &self.params[index];
            Error::FromSqlConversion {
                index,
                name: param.name.clone(),
                ty: param.ty.unwrap_or(Type::Other(0)),
                source,
            }
        })
    }

    /// Argument `index` (from 0).
    pub fn get_ref(&self, index: usize) -> Result<&Value> {
        self.values
            .get(index)
            .ok_or(Error::InvalidColumnIndex(index))
    }
}

/// The rows of a virtual table, which are added each time it's read, see
/// [`Connection::create_virtual_table`](crate::Connection::create_virtual_table).
#[derive(Debug)]
pub struct VirtualTableRows {
    table: VSQLHTABLE,
    columns: Vec<Option<Type>>,
    // A VSQL routine failed, so the statement fails with its error.
    failed: bool,
}

impl VirtualTableRows {
    /// Adds a row, with a value for each column (in the order of the CREATE
    /// VIRTUAL TABLE), such as `vsql::params!["Apple", "0.42", true, None::<&str>]`.
    /// A column that isn't given is NULL.
    pub fn add_row<P: Params>(&mut self, row: P) -> Result<()> {
        if self.failed {
            return Err(routine_failed());
        }
        let (table, columns) = (self.table, &self.columns);
        let result = row.with_args(|args| {
            for (i, arg) in args.into_iter().enumerate() {
                let Arg::Value(value) = arg else {
                    return Err(Error::InvalidParameter {
                        index: i + 1,
                        message: "a column of a virtual table can't be read from a reader"
                            .to_string(),
                    });
                };
                let value = convert(value, columns.get(i).copied().flatten());
                set(&value, i + 1, |ty, ptr, len| unsafe {
                    VSQLSetColumn(table, (i + 1) as SQLSMALLINT, ty, ptr, len)
                })?;
            }
            let added = unsafe { VSQLAddRow(table) } == SQL_SUCCESS;
            added.then_some(()).ok_or_else(routine_failed)
        });
        if result.as_ref().is_err_and(is_routine_failure) {
            self.failed = true;
        }
        result
    }
}

/// A registered function or virtual table, which the connection keeps until
/// it's closed.
pub(crate) type Callback = Box<dyn Any + Send>;

type FunctionCall = dyn FnMut(&Arguments) -> Result<Value> + Send;
type TableRead = dyn FnMut(&mut VirtualTableRows) -> Result<()> + Send;

struct Function {
    names: Vec<String>,
    returns: Option<Type>,
    f: Box<FunctionCall>,
}

struct Table {
    columns: Vec<Option<Type>>,
    f: Box<TableRead>,
}

#[derive(Debug, Clone)]
struct Parameter {
    name: String,
    ty: Option<Type>,
}

/// Registers a function on a connection, and returns what the connection must
/// keep until it's closed.
pub(crate) fn create_function<F, T>(
    dbc: SQLHDBC,
    create_function: &str,
    mut f: F,
) -> Result<Callback>
where
    F: FnMut(&Arguments) -> Result<T> + Send + 'static,
    T: ToSql,
{
    let (names, returns) = parse_create_function(create_function);
    let mut function = Box::new(Function {
        names,
        returns,
        f: Box::new(move |args| f(args)?.to_sql()),
    });
    let data = &mut *function as *mut Function as SQLPOINTER;
    let len = raw::length::<SQLSMALLINT>(create_function.len(), "CREATE FUNCTION")?;
    let rc = unsafe {
        VSQLCreateFunction(
            dbc,
            create_function.as_ptr(),
            len,
            Some(call_function),
            data,
        )
    };
    raw::check(rc, SQL_HANDLE_DBC, dbc)?;
    Ok(function)
}

/// Registers a virtual table on a connection, and returns what the connection
/// must keep until it's closed.
pub(crate) fn create_virtual_table<F>(
    dbc: SQLHDBC,
    create_virtual_table: &str,
    f: F,
) -> Result<Callback>
where
    F: FnMut(&mut VirtualTableRows) -> Result<()> + Send + 'static,
{
    let mut table = Box::new(Table {
        columns: parse_columns(create_virtual_table),
        f: Box::new(f),
    });
    let data = &mut *table as *mut Table as SQLPOINTER;
    let len = raw::length::<SQLSMALLINT>(create_virtual_table.len(), "CREATE VIRTUAL TABLE")?;
    let rc = unsafe {
        VSQLCreateVirtualTable(
            dbc,
            create_virtual_table.as_ptr(),
            len,
            Some(read_table),
            data,
        )
    };
    raw::check(rc, SQL_HANDLE_DBC, dbc)?;
    Ok(table)
}

unsafe extern "C" fn call_function(
    call: VSQLHFUNC,
    count: SQLSMALLINT,
    data: SQLPOINTER,
) -> SQLRETURN {
    let function = &mut *(data as *mut Function);
    let args: Option<Vec<(Value, Parameter)>> = (1..=count.max(0))
        .map(|n| {
            let ty = describe_argument(call, n)?;
            let value = get_argument(call, n, Some(ty))?;
            let name = function.names.get(n as usize - 1).cloned();
            let name = name.unwrap_or_default();
            Some((value, Parameter { name, ty: Some(ty) }))
        })
        .collect();
    let values: Option<(Vec<Value>, Vec<Parameter>)> = args.map(|args| args.into_iter().unzip());
    let returns = function.returns;
    let result = values
        .ok_or_else(routine_failed)
        .and_then(|(values, params)| run(|| (function.f)(&Arguments { values, params })))
        .and_then(|value| {
            set(&convert(value, returns), 0, |ty, ptr, len| {
                VSQLSetResult(call, ty, ptr, len)
            })
        });
    match result {
        Ok(()) => SQL_SUCCESS,
        Err(e) => set_error(call, &e),
    }
}

unsafe extern "C" fn read_table(table: VSQLHTABLE, _: SQLINTEGER, data: SQLPOINTER) -> SQLRETURN {
    // All of the rows are added in the first call (batch 0), which ends the
    // read.
    let state = &mut *(data as *mut Table);
    let mut rows = VirtualTableRows {
        table,
        columns: state.columns.clone(),
        failed: false,
    };
    let result = run(|| (state.f)(&mut rows));
    match result {
        Err(_) if rows.failed => SQL_ERROR,
        Ok(()) => VSQLEndTable(table),
        Err(e) => set_error(table, &e),
    }
}

/// Runs a callback, and a panic is an error, since it can't unwind into C.
fn run<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    panic::catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|payload| {
        let message = payload
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| payload.downcast_ref::<String>().cloned())
            .unwrap_or_else(|| "the function panicked".to_string());
        Err(Error::sql("38000", message))
    })
}

/// Sets the error of a call (or a table read) and returns SQL_ERROR. A vsql
/// error keeps its SQLSTATE, and any other error is 38000 (external routine
/// exception).
fn set_error(handle: SQLINTEGER, e: &Error) -> SQLRETURN {
    if is_routine_failure(e) {
        return SQL_ERROR;
    }
    let (sqlstate, message) = match e {
        Error::Sql {
            sqlstate, message, ..
        } => (sqlstate.as_str(), message.clone()),
        e => ("38000", e.to_string()),
    };
    let sqlstate = CString::new(sqlstate).unwrap_or_default();
    // The message is cut to the longest that VSQLSetError takes.
    let end = message
        .char_indices()
        .map(|(i, c)| i + c.len_utf8())
        .take_while(|&end| end <= i16::MAX as usize)
        .last()
        .unwrap_or(0);
    unsafe {
        VSQLSetError(
            handle,
            sqlstate.as_ptr() as *const SQLCHAR,
            message.as_ptr(),
            end as SQLSMALLINT,
        );
    }
    SQL_ERROR
}

const ROUTINE_FAILED: &str = "a vsql routine failed, so the statement fails with its error";

/// The error of a VSQL routine that failed, which the statement fails with
/// (libvsql has already set it).
fn routine_failed() -> Error {
    Error::sql("HY000", ROUTINE_FAILED)
}

fn is_routine_failure(e: &Error) -> bool {
    matches!(e, Error::Sql { message, .. } if message == ROUTINE_FAILED)
}

/// The type of argument n (from 1) of a call, or None if a VSQL routine
/// failed.
unsafe fn describe_argument(call: VSQLHFUNC, n: SQLSMALLINT) -> Option<Type> {
    let (mut ty, mut size, mut digits) = (0, 0, 0);
    ok(VSQLDescribeArgument(
        call,
        n,
        &mut ty,
        &mut size,
        &mut digits,
    ))?;
    Some(Type::from_code(ty))
}

/// Gets argument n (from 1) of a call, or None if a VSQL routine failed.
unsafe fn get_argument(call: VSQLHFUNC, n: SQLSMALLINT, ty: Option<Type>) -> Option<Value> {
    let mut ind: SQLINTEGER = 0;
    let get = |target, ptr: SQLPOINTER, len, ind: &mut SQLINTEGER| unsafe {
        VSQLGetArgument(call, n, target, ptr, len, ind)
    };
    let kind = ty.map_or(Kind::Text, Kind::of);
    let value = match kind {
        Kind::Integer => {
            let mut x: i64 = 0;
            ok(get(
                SQL_BIGINT,
                &mut x as *mut i64 as SQLPOINTER,
                0,
                &mut ind,
            ))?;
            Value::Integer(x)
        }
        Kind::Double => {
            let mut x: f64 = 0.0;
            ok(get(
                SQL_DOUBLE,
                &mut x as *mut f64 as SQLPOINTER,
                0,
                &mut ind,
            ))?;
            Value::Double(x)
        }
        Kind::Real => {
            let mut x: f32 = 0.0;
            ok(get(SQL_REAL, &mut x as *mut f32 as SQLPOINTER, 0, &mut ind))?;
            Value::Double(f64::from(x))
        }
        Kind::Binary => Value::Binary(get_bytes(get, SQL_BINARY, &mut ind, 0)?),
        Kind::Text => {
            let bytes = get_bytes(get, SQL_CHAR, &mut ind, 1)?;
            if ind == SQL_NULL_DATA {
                // A NULL isn't parsed (an empty string isn't a DATE, for
                // example).
                return Some(Value::Null);
            }
            let s = String::from_utf8(bytes).ok()?;
            Value::parse(s, ty.unwrap_or(Type::CharacterVarying)).ok()?
        }
    };
    Some(if ind == SQL_NULL_DATA {
        Value::Null
    } else {
        value
    })
}

/// Gets a string (with a null terminator, which isn't returned) or binary
/// argument. After a truncation, VSQLGetArgument gets the whole value again,
/// so it's got again with a buffer that's large enough.
fn get_bytes(
    get: impl Fn(SQLSMALLINT, SQLPOINTER, SQLINTEGER, &mut SQLINTEGER) -> SQLRETURN,
    target: SQLSMALLINT,
    ind: &mut SQLINTEGER,
    terminator: usize,
) -> Option<Vec<u8>> {
    let mut buf = vec![0u8; 256];
    loop {
        let rc = get(
            target,
            buf.as_mut_ptr() as SQLPOINTER,
            buf.len() as SQLINTEGER,
            ind,
        );
        ok(rc)?;
        if *ind == SQL_NULL_DATA {
            return Some(Vec::new());
        }
        let len = *ind as usize;
        if rc == SQL_SUCCESS_WITH_INFO && len + terminator > buf.len() {
            buf = vec![0u8; len + terminator];
            continue;
        }
        buf.truncate(len);
        return Some(buf);
    }
}

fn ok(rc: SQLRETURN) -> Option<()> {
    (rc == SQL_SUCCESS || rc == SQL_SUCCESS_WITH_INFO).then_some(())
}

/// Sets a result or column with `set` (ValueType, Value, StrLen_or_Ind). A
/// NULL isn't set, since that's what a result or column is if it isn't.
fn set(
    value: &Value,
    index: usize,
    set: impl FnOnce(SQLSMALLINT, SQLPOINTER, SQLINTEGER) -> SQLRETURN,
) -> Result<()> {
    let mut param = value.to_param(index)?;
    let rc = match &mut param.value {
        // A Value isn't read from a reader (AtExec).
        ParamValue::Null | ParamValue::AtExec(_) => return Ok(()),
        ParamValue::BigInt(x) => set(param.value_type, x as *mut i64 as SQLPOINTER, 0),
        ParamValue::Double(x) => set(param.value_type, x as *mut f64 as SQLPOINTER, 0),
        // A length of 0 isn't valid, so an empty string is null terminated.
        ParamValue::Text(s) if s.is_empty() => {
            set(param.value_type, b"\0".as_ptr() as SQLPOINTER, SQL_NTS)
        }
        ParamValue::Binary(b) if b.is_empty() => {
            set(param.value_type, b"\0".as_ptr() as SQLPOINTER, SQL_NTS)
        }
        ParamValue::Text(s) => {
            let len = raw::length(s.len(), "value")?;
            set(param.value_type, s.as_mut_ptr() as SQLPOINTER, len)
        }
        ParamValue::Binary(b) => {
            let len = raw::length(b.len(), "value")?;
            set(param.value_type, b.as_mut_ptr() as SQLPOINTER, len)
        }
    };
    if rc == SQL_SUCCESS {
        Ok(())
    } else {
        Err(routine_failed())
    }
}

/// A datetime for a result or column of another datetime type, which it's cast
/// from as a string, so it has to be in the type's own format (a DATE can't
/// have a time zone, for example). A TIME or TIMESTAMP is in UTC.
fn convert(value: Value, ty: Option<Type>) -> Value {
    match (value, ty) {
        (Value::Timestamp(ts), Some(Type::Date)) => Value::Date(utc_timestamp(ts).date),
        (Value::Timestamp(ts), Some(Type::Time)) => Value::Time(utc_timestamp(ts).time),
        (Value::Timestamp(ts), Some(Type::TimeWithTimeZone)) => Value::Time(ts.time),
        (Value::Timestamp(ts), Some(Type::Timestamp)) => Value::Timestamp(utc_timestamp(ts)),
        (Value::Time(t), Some(Type::Time)) => {
            let ts = utc_timestamp(Timestamp {
                date: Date {
                    year: 2000,
                    month: 1,
                    day: 1,
                },
                time: t,
            });
            Value::Time(ts.time)
        }
        (value, _) => value,
    }
}

/// A timestamp in UTC, without an offset.
fn utc_timestamp(ts: Timestamp) -> Timestamp {
    let Some(offset) = ts.time.offset else {
        return ts;
    };
    let minutes = i64::from(ts.time.hour) * 60 + i64::from(ts.time.minute) - i64::from(offset);
    let days = days_from_civil(ts.date) + minutes.div_euclid(1440);
    let minutes = minutes.rem_euclid(1440);
    Timestamp {
        date: civil_from_days(days),
        time: Time {
            hour: (minutes / 60) as u8,
            minute: (minutes % 60) as u8,
            offset: None,
            ..ts.time
        },
    }
}

// Days since 1970-01-01 in the proleptic Gregorian calendar, and back (see
// https://howardhinnant.github.io/date_algorithms.html).
fn days_from_civil(date: Date) -> i64 {
    let (m, d) = (i64::from(date.month), i64::from(date.day));
    let y = i64::from(date.year) - i64::from(m <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(days: i64) -> Date {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
    let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
    Date { year, month, day }
}

/// The name of each parameter (empty when it doesn't have one) and the return
/// type of a CREATE FUNCTION, "CREATE FUNCTION name([param] type, ...) RETURNS
/// type characteristic...". The parameters are split the same way as vsql does
/// (at the commas that aren't in parentheses), and a parameter is a type, or a
/// name and a type. A return type that isn't known is None.
fn parse_create_function(create_function: &str) -> (Vec<String>, Option<Type>) {
    let Some(open) = create_function.find('(') else {
        return (Vec::new(), None);
    };
    let (params, close) = split_list(&create_function[open + 1..]);
    let names = params
        .into_iter()
        .map(|param| match type_from_name(param) {
            Some(_) => String::new(),
            None => param.split_whitespace().next().unwrap_or("").to_string(),
        })
        .collect();
    // The return type is the words after RETURNS, up to the first
    // characteristic.
    let rest = create_function.get(open + close + 2..).unwrap_or("");
    let returns = rest
        .split_whitespace()
        .skip_while(|word| !word.eq_ignore_ascii_case("RETURNS"))
        .skip(1)
        .take_while(|word| !CHARACTERISTICS.iter().any(|c| word.eq_ignore_ascii_case(c)))
        .collect::<Vec<_>>()
        .join(" ");
    (names, type_from_name(&returns))
}

/// The first word of each routine characteristic, and of what comes after
/// them.
const CHARACTERISTICS: [&str; 12] = [
    "LANGUAGE",
    "NO",
    "CONTAINS",
    "READS",
    "MODIFIES",
    "CALLED",
    "RETURNS",
    "NOT",
    "DETERMINISTIC",
    "PARAMETER",
    "SPECIFIC",
    "EXTERNAL",
];

/// The type of each column of a CREATE VIRTUAL TABLE, "CREATE VIRTUAL TABLE
/// name (column type, ...)".
fn parse_columns(create_virtual_table: &str) -> Vec<Option<Type>> {
    let Some(open) = create_virtual_table.find('(') else {
        return Vec::new();
    };
    split_list(&create_virtual_table[open + 1..])
        .0
        .into_iter()
        .map(|column| {
            let column = column.trim_start();
            // The name can be quoted.
            let rest = match column.strip_prefix('"') {
                Some(quoted) => quoted.find('"').map_or("", |end| &quoted[end + 1..]),
                None => column
                    .split_once(char::is_whitespace)
                    .map_or("", |(_, ty)| ty),
            };
            type_from_name(rest)
        })
        .collect()
}

/// The items of a list (after its open parenthesis), split at the commas that
/// aren't in parentheses or quotes, and the position of the close parenthesis.
/// Empty items are left out, so "()" has none.
fn split_list(list: &str) -> (Vec<&str>, usize) {
    let (mut items, mut depth, mut start, mut quoted) = (Vec::new(), 0, 0, false);
    for (i, c) in list.char_indices() {
        match c {
            '"' => quoted = !quoted,
            _ if quoted => {}
            '(' => depth += 1,
            ')' if depth == 0 => {
                items.push(list[start..i].trim());
                items.retain(|item: &&str| !item.is_empty());
                return (items, i);
            }
            ')' => depth -= 1,
            ',' if depth == 0 => {
                items.push(list[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    items.push(list[start..].trim());
    items.retain(|item| !item.is_empty());
    (items, list.len())
}

/// The type of a name, such as "NUMERIC(5, 2)" or "TIME(6) WITH TIME ZONE"
/// (the sizes, in parentheses, are left out), or None if it isn't known.
fn type_from_name(name: &str) -> Option<Type> {
    let mut words = String::new();
    let mut depth = 0;
    for c in name.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            c if depth == 0 => words.push(c.to_ascii_uppercase()),
            _ => {}
        }
    }
    let words = words.split_whitespace().collect::<Vec<_>>().join(" ");
    TYPE_NAMES
        .iter()
        .find(|(name, _)| *name == words)
        .map(|&(_, ty)| ty)
        .or_else(|| {
            INTERVALS
                .iter()
                .map(|&fields| Type::Interval(fields))
                .find(|ty| ty.name() == words)
        })
}

const TYPE_NAMES: [(&str, Type); 32] = [
    ("SMALLINT", Type::SmallInt),
    ("INTEGER", Type::Integer),
    ("INT", Type::Integer),
    ("BIGINT", Type::BigInt),
    ("REAL", Type::Real),
    ("DOUBLE PRECISION", Type::DoublePrecision),
    ("FLOAT", Type::DoublePrecision),
    ("DECIMAL", Type::Decimal),
    ("DEC", Type::Decimal),
    ("NUMERIC", Type::Numeric),
    ("DECFLOAT", Type::DecFloat),
    ("CHARACTER", Type::Character),
    ("CHAR", Type::Character),
    ("CHARACTER VARYING", Type::CharacterVarying),
    ("CHAR VARYING", Type::CharacterVarying),
    ("VARCHAR", Type::CharacterVarying),
    ("CHARACTER LARGE OBJECT", Type::CharacterLargeObject),
    ("CHAR LARGE OBJECT", Type::CharacterLargeObject),
    ("CLOB", Type::CharacterLargeObject),
    ("BINARY", Type::Binary),
    ("BINARY VARYING", Type::BinaryVarying),
    ("VARBINARY", Type::BinaryVarying),
    ("BINARY LARGE OBJECT", Type::BinaryLargeObject),
    ("BLOB", Type::BinaryLargeObject),
    ("BOOLEAN", Type::Boolean),
    ("DATE", Type::Date),
    ("TIME", Type::Time),
    ("TIME WITHOUT TIME ZONE", Type::Time),
    ("TIME WITH TIME ZONE", Type::TimeWithTimeZone),
    ("TIMESTAMP", Type::Timestamp),
    ("TIMESTAMP WITHOUT TIME ZONE", Type::Timestamp),
    ("TIMESTAMP WITH TIME ZONE", Type::TimestampWithTimeZone),
];

const INTERVALS: [IntervalFields; 13] = [
    IntervalFields::Year,
    IntervalFields::Month,
    IntervalFields::Day,
    IntervalFields::Hour,
    IntervalFields::Minute,
    IntervalFields::Second,
    IntervalFields::YearToMonth,
    IntervalFields::DayToHour,
    IntervalFields::DayToMinute,
    IntervalFields::DayToSecond,
    IntervalFields::HourToMinute,
    IntervalFields::HourToSecond,
    IntervalFields::MinuteToSecond,
];
