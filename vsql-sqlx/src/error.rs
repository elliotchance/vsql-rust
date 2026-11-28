use std::borrow::Cow;
use std::error::Error as StdError;
use std::fmt;

use sqlx_core::error::{DatabaseError, ErrorKind};
use sqlx_core::Error;

/// An error from vsql, which is a `sqlx::Error::Database`. Its code is the
/// SQLSTATE (such as `"42P01"` for an undefined table) of an error from vsql
/// (a [`vsql::Error::Sql`]).
#[derive(Debug)]
pub struct VsqlDatabaseError {
    error: vsql::Error,
    message: String,
}

impl VsqlDatabaseError {
    /// The error from vsql.
    pub fn vsql_error(&self) -> &vsql::Error {
        &self.error
    }
}

pub(crate) fn error(error: vsql::Error) -> Error {
    let message = match &error {
        vsql::Error::Sql { message, .. } => message.clone(),
        other => other.to_string(),
    };
    Error::Database(Box::new(VsqlDatabaseError { error, message }))
}

/// The connection's thread stopped, because a closure given to
/// [`call`](crate::VsqlConnection::call) panicked.
pub(crate) fn crashed<E>(_: E) -> Error {
    Error::WorkerCrashed
}

impl fmt::Display for VsqlDatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.error.fmt(f)
    }
}

impl StdError for VsqlDatabaseError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.error)
    }
}

impl DatabaseError for VsqlDatabaseError {
    fn message(&self) -> &str {
        &self.message
    }

    fn code(&self) -> Option<Cow<'_, str>> {
        self.error.sqlstate().map(Cow::Borrowed)
    }

    fn as_error(&self) -> &(dyn StdError + Send + Sync + 'static) {
        self
    }

    fn as_error_mut(&mut self) -> &mut (dyn StdError + Send + Sync + 'static) {
        self
    }

    fn into_error(self: Box<Self>) -> Box<dyn StdError + Send + Sync + 'static> {
        self
    }

    fn constraint(&self) -> Option<&str> {
        self.error.diagnostics()?.constraint_name.as_deref()
    }

    fn table(&self) -> Option<&str> {
        self.error.diagnostics()?.table_name.as_deref()
    }

    fn kind(&self) -> ErrorKind {
        match self.error.sqlstate() {
            Some("23505") => ErrorKind::UniqueViolation,
            Some("23503") => ErrorKind::ForeignKeyViolation,
            Some("23502") => ErrorKind::NotNullViolation,
            Some("23514") => ErrorKind::CheckViolation,
            _ => ErrorKind::Other,
        }
    }
}
