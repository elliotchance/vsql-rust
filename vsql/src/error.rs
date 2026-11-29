use std::error;
use std::fmt;
use std::path::PathBuf;

use crate::types::{FromSqlError, Type};

/// A `Result` with an [`Error`].
pub type Result<T, E = Error> = std::result::Result<T, E>;

/// An error from vsql, or from converting a value.
#[derive(Debug)]
#[non_exhaustive]
pub enum Error {
    /// An error from vsql, with its SQLSTATE (such as `"42P01"` for an
    /// undefined table), message and [`Diagnostics`].
    #[non_exhaustive]
    Sql {
        sqlstate: String,
        message: String,
        diagnostics: Box<Diagnostics>,
    },

    /// The path of a database isn't valid UTF-8.
    InvalidPath(PathBuf),

    /// A parameter (starting at 1) can't be sent as its SQL value.
    InvalidParameter { index: usize, message: String },

    /// The number of parameters given (the first) isn't the number of
    /// parameters (`?`) of the statement (the second).
    InvalidParameterCount(usize, usize),
    /// A named parameter that isn't in the statement.
    InvalidParameterName(String),

    /// A Rust value couldn't be converted to an SQL value (see
    /// [`ToSql`](crate::ToSql)).
    ToSqlConversion(Box<dyn error::Error + Send + Sync>),

    /// There's no column at the index (starting at 0).
    InvalidColumnIndex(usize),

    /// There's no column with the name.
    InvalidColumnName(String),

    /// The value of a column (starting at 0) couldn't be converted to the Rust
    /// type.
    FromSqlConversion {
        index: usize,
        name: String,
        ty: Type,
        source: FromSqlError,
    },

    /// `query_row` returned no rows.
    QueryReturnedNoRows,

    /// A savepoint that's still active has the name (see
    /// [`Transaction::savepoint_with_name`](crate::Transaction::savepoint_with_name)).
    SavepointNameInUse(String),
    /// `execute` was given a query (a statement that returns rows, such as a
    /// SELECT), which isn't executed. Use `query` or `query_row` instead.
    ExecuteReturnedResults,
    /// A row couldn't be deserialized, such as a missing column (see
    /// [`from_row`](crate::from_row), with the `serde` feature).
    #[cfg(feature = "serde")]
    Deserialize(String),
    /// The connection of an [`AsyncConnection`](crate::AsyncConnection) has
    /// been closed.
    ConnectionClosed,
}

impl Error {
    /// An error with a SQLSTATE and message, such as one that a custom
    /// function returns (see
    /// [`Connection::create_function`](crate::Connection::create_function)).
    ///
    /// ```
    /// let e = vsql::Error::sql("22003", "amount is negative");
    /// assert_eq!(e.sqlstate(), Some("22003"));
    /// ```
    pub fn sql(sqlstate: impl Into<String>, message: impl Into<String>) -> Error {
        Error::Sql {
            sqlstate: sqlstate.into(),
            message: message.into(),
            diagnostics: Box::default(),
        }
    }

    /// The SQLSTATE of an error from vsql, such as `"42P01"` for an undefined
    /// table.
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Error::Sql { sqlstate, .. } => Some(sqlstate),
            _ => None,
        }
    }

    /// The diagnostics of an error from vsql, such as the constraint that was
    /// violated.
    ///
    /// ```
    /// # fn main() -> vsql::Result<()> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// conn.execute("CREATE TABLE foo (x INTEGER PRIMARY KEY)", ())?;
    /// conn.execute("INSERT INTO foo (x) VALUES (1)", ())?;
    ///
    /// let err = conn.execute("INSERT INTO foo (x) VALUES (1)", ()).unwrap_err();
    /// let diagnostics = err.diagnostics().unwrap();
    /// assert_eq!(diagnostics.constraint_name.as_deref(), Some("FOO_PRIMARY_KEY"));
    /// assert_eq!(diagnostics.table_name.as_deref(), Some("FOO"));
    /// # Ok(())
    /// # }
    /// ```
    pub fn diagnostics(&self) -> Option<&Diagnostics> {
        match self {
            Error::Sql { diagnostics, .. } => Some(diagnostics),
            _ => None,
        }
    }
}

/// The diagnostics of an error from vsql (see [`Error::diagnostics`]). Each is
/// None when it doesn't apply to the error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Diagnostics {
    /// The catalog of the constraint that was violated.
    pub constraint_catalog: Option<String>,
    /// The schema of the constraint that was violated.
    pub constraint_schema: Option<String>,
    /// The name of the constraint that was violated (a constraint that wasn't
    /// named has a generated name, such as `FOO_PRIMARY_KEY`).
    pub constraint_name: Option<String>,
    /// The catalog of the table.
    pub catalog_name: Option<String>,
    /// The schema of the table.
    pub schema_name: Option<String>,
    /// The table, such as the one that doesn't exist, or that has the
    /// constraint that was violated.
    pub table_name: Option<String>,
    /// The column, such as the one that doesn't exist.
    pub column_name: Option<String>,
    /// The cursor, for an invalid cursor state.
    pub cursor_name: Option<String>,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Sql {
                sqlstate, message, ..
            } => write!(f, "{message} (SQLSTATE {sqlstate})"),
            Error::InvalidPath(path) => write!(f, "the path isn't valid UTF-8: {}", path.display()),
            Error::InvalidParameter { index, message } => write!(f, "parameter {index}: {message}"),
            Error::InvalidParameterCount(given, expected) => write!(
                f,
                "wrong number of parameters: {given} given, {expected} expected"
            ),
            Error::InvalidParameterName(name) => write!(f, "there's no parameter :{name}"),
            Error::ToSqlConversion(e) => e.fmt(f),
            Error::InvalidColumnIndex(index) => write!(f, "there's no column {index}"),
            Error::InvalidColumnName(name) => write!(f, "there's no column named {name}"),
            Error::FromSqlConversion {
                index,
                name,
                ty,
                source,
            } => write!(f, "column {index} ({name}, {ty}): {source}"),
            Error::QueryReturnedNoRows => f.write_str("the query returned no rows"),
            Error::SavepointNameInUse(name) => {
                write!(f, "a savepoint that's still active is named {name:?}")
            }
            Error::ExecuteReturnedResults => {
                f.write_str("execute was given a query, which returns rows")
            }
            #[cfg(feature = "serde")]
            Error::Deserialize(message) => f.write_str(message),
            Error::ConnectionClosed => f.write_str("the connection has been closed"),
        }
    }
}

impl error::Error for Error {
    fn source(&self) -> Option<&(dyn error::Error + 'static)> {
        match self {
            Error::FromSqlConversion { source, .. } => Some(source),
            Error::ToSqlConversion(e) => Some(&**e),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::error::Error as _;
    use std::path::PathBuf;

    use super::*;
    use crate::types::{FromSqlError, Type};

    #[test]
    fn errors() {
        let to_sql = Error::ToSqlConversion("too big".into());
        let from_sql = Error::FromSqlConversion {
            index: 1,
            name: "X".to_string(),
            ty: Type::Integer,
            source: FromSqlError::OutOfRange,
        };
        for (err, message) in [
            (
                Error::SavepointNameInUse("a".to_string()),
                "a savepoint that's still active is named \"a\"",
            ),
            (
                Error::InvalidPath(PathBuf::from("a/b")),
                "the path isn't valid UTF-8: a/b",
            ),
            (
                Error::InvalidParameter {
                    index: 2,
                    message: "bad".to_string(),
                },
                "parameter 2: bad",
            ),
            (Error::InvalidColumnIndex(3), "there's no column 3"),
            (
                Error::InvalidColumnName("Y".to_string()),
                "there's no column named Y",
            ),
            (Error::QueryReturnedNoRows, "the query returned no rows"),
        ] {
            assert_eq!(err.to_string(), message);
            assert_eq!(err.sqlstate(), None);
            assert!(err.diagnostics().is_none());
            assert!(err.source().is_none());
        }

        assert_eq!(to_sql.to_string(), "too big");
        assert_eq!(to_sql.source().unwrap().to_string(), "too big");
        assert_eq!(
            from_sql.to_string(),
            "column 1 (X, INTEGER): the value is out of range"
        );
        assert_eq!(
            from_sql.source().unwrap().to_string(),
            "the value is out of range"
        );
    }
}
