//! [`VsqlConnection`], its rows and its transactions.

use std::num::NonZeroU32;
use std::ops::Range;
use std::ptr::NonNull;

use diesel::connection::{
    CacheSize, Connection, ConnectionSealed, DefaultLoadingMode, DynInstrumentation,
    Instrumentation, InstrumentationEvent, LoadConnection, SimpleConnection, StrQueryHelper,
    TransactionDepthChange, TransactionManager, TransactionManagerStatus,
};
use diesel::expression::QueryMetadata;
use diesel::query_builder::{Query, QueryBuilder, QueryFragment, QueryId};
use diesel::result::{
    ConnectionError, ConnectionResult, DatabaseErrorInformation, DatabaseErrorKind, Error,
    QueryResult, SqlState,
};
use diesel::row::{Field, PartialRow, Row, RowIndex, RowSealed};
use vsql::Value;

use crate::backend::{Vsql, VsqlBindCollector};
use crate::query_builder::VsqlQueryBuilder;

/// A connection to a vsql database.
///
/// [`establish`](Connection::establish) opens a database file (which is
/// created if it doesn't exist), or an in-memory database for `":memory:"`.
/// A [`vsql::Connection`] that's already open can be converted to one.
///
/// ```
/// use diesel::prelude::*;
/// use diesel::connection::SimpleConnection;
/// use vsql_diesel::VsqlConnection;
///
/// diesel::table! {
///     users (id) {
///         id -> Integer,
///         name -> Text,
///     }
/// }
///
/// # fn main() -> Result<(), Box<dyn std::error::Error>> {
/// let mut conn = VsqlConnection::establish(":memory:")?;
/// conn.batch_execute("CREATE TABLE users (id INTEGER PRIMARY KEY, name VARCHAR(100))")?;
///
/// diesel::insert_into(users::table)
///     .values((users::id.eq(1), users::name.eq("Alice")))
///     .execute(&mut conn)?;
/// let names: Vec<String> = users::table.select(users::name).load(&mut conn)?;
/// assert_eq!(names, ["Alice"]);
/// # Ok(())
/// # }
/// ```
///
/// Each statement is committed when it finishes, unless it's in a
/// transaction ([`Connection::transaction`]). A transaction in a
/// transaction is a savepoint.
///
/// The rows of a query are all read before they're returned, and statements
/// aren't cached (so [`set_prepared_statement_cache_size`](Connection::set_prepared_statement_cache_size)
/// doesn't do anything).
pub struct VsqlConnection {
    raw: RawConnection,
    transaction_manager: VsqlTransactionManager,
    instrumentation: DynInstrumentation,
}

impl From<vsql::Connection> for VsqlConnection {
    fn from(conn: vsql::Connection) -> Self {
        VsqlConnection {
            raw: RawConnection::new(conn),
            transaction_manager: VsqlTransactionManager::default(),
            instrumentation: DynInstrumentation::none(),
        }
    }
}

impl std::fmt::Debug for VsqlConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VsqlConnection")
            .field("transaction_manager", &self.transaction_manager)
            .finish_non_exhaustive()
    }
}

impl VsqlConnection {
    fn open(database_url: &str) -> vsql::Result<VsqlConnection> {
        let conn = match database_url {
            ":memory:" => vsql::Connection::open_in_memory()?,
            path => vsql::Connection::open(path)?,
        };

        Ok(VsqlConnection::from(conn))
    }

    /// Calls `f` between the start and finish events of a query.
    fn instrumented<T>(
        &mut self,
        query: &dyn diesel::connection::DebugQuery,
        f: impl FnOnce(&vsql::Connection) -> QueryResult<T>,
    ) -> QueryResult<T> {
        self.instrumentation
            .on_connection_event(InstrumentationEvent::start_query(query));
        let result = f(self.raw.conn());
        self.instrumentation
            .on_connection_event(InstrumentationEvent::finish_query(
                query,
                result.as_ref().err(),
            ));

        result
    }
}

/// The SQL and parameters of a query.
fn build_query<T: QueryFragment<Vsql>>(source: &T) -> QueryResult<(String, Vec<Value>)> {
    let mut query_builder = VsqlQueryBuilder::new();
    source.to_sql(&mut query_builder, &Vsql)?;
    let mut collector = VsqlBindCollector::default();
    source.collect_binds(&mut collector, &mut (), &Vsql)?;

    Ok((query_builder.finish(), collector.binds))
}

impl SimpleConnection for VsqlConnection {
    /// Executes SQL that has any number of statements separated by `;`, see
    /// [`vsql::Connection::execute_batch`].
    fn batch_execute(&mut self, query: &str) -> QueryResult<()> {
        self.instrumented(&StrQueryHelper::new(query), |conn| {
            conn.execute_batch(query).map_err(error)
        })
    }
}

impl ConnectionSealed for VsqlConnection {}

impl Connection for VsqlConnection {
    type Backend = Vsql;
    type TransactionManager = VsqlTransactionManager;

    /// Opens a database file, which is created if it doesn't exist, or an
    /// in-memory database for `":memory:"`.
    fn establish(database_url: &str) -> ConnectionResult<Self> {
        let mut instrumentation = DynInstrumentation::default_instrumentation();
        instrumentation.on_connection_event(InstrumentationEvent::start_establish_connection(
            database_url,
        ));
        let result = VsqlConnection::open(database_url)
            .map_err(|e| ConnectionError::BadConnection(e.to_string()));
        instrumentation.on_connection_event(InstrumentationEvent::finish_establish_connection(
            database_url,
            result.as_ref().err(),
        ));
        let mut conn = result?;
        conn.instrumentation = instrumentation;

        Ok(conn)
    }

    fn execute_returning_count<T>(&mut self, source: &T) -> QueryResult<usize>
    where
        T: QueryFragment<Self::Backend> + QueryId,
    {
        self.instrumented(&diesel::debug_query::<Vsql, _>(source), |conn| {
            let (sql, params) = build_query(source)?;
            conn.execute(&sql, vsql::params_from_iter(params))
                .map_err(error)
        })
    }

    fn transaction_state(&mut self) -> &mut VsqlTransactionManager {
        &mut self.transaction_manager
    }

    fn instrumentation(&mut self) -> &mut dyn Instrumentation {
        &mut *self.instrumentation
    }

    fn set_instrumentation(&mut self, instrumentation: impl Instrumentation) {
        self.instrumentation = instrumentation.into();
    }

    fn set_prepared_statement_cache_size(&mut self, _: CacheSize) {}
}

impl LoadConnection<DefaultLoadingMode> for VsqlConnection {
    type Cursor<'conn, 'query> = std::vec::IntoIter<QueryResult<VsqlRow>>;
    type Row<'conn, 'query> = VsqlRow;

    fn load<'conn, 'query, T>(
        &'conn mut self,
        source: T,
    ) -> QueryResult<Self::Cursor<'conn, 'query>>
    where
        T: Query + QueryFragment<Self::Backend> + QueryId + 'query,
        Self::Backend: QueryMetadata<T::SqlType>,
    {
        let rows = self.instrumented(&diesel::debug_query::<Vsql, _>(&source), |conn| {
            let (sql, params) = build_query(&source)?;
            let mut stmt = conn.prepare(&sql).map_err(error)?;
            let rows = stmt.query(vsql::params_from_iter(params)).map_err(error)?;
            rows.map(|row| row.map(VsqlRow).map_err(error))
                .collect::<QueryResult<Vec<_>>>()
        })?;

        Ok(rows.into_iter().map(Ok).collect::<Vec<_>>().into_iter())
    }
}

#[cfg(feature = "r2d2")]
impl diesel::r2d2::R2D2Connection for VsqlConnection {
    fn ping(&mut self) -> QueryResult<()> {
        self.batch_execute("VALUES 1")
    }

    fn is_broken(&mut self) -> bool {
        VsqlTransactionManager::is_broken_transaction_manager(self)
    }
}

/// The vsql connection, and the transaction and savepoints that are active.
///
/// The transaction and savepoints borrow the connection, which is on the heap
/// and freed after them.
struct RawConnection {
    conn: NonNull<vsql::Connection>,
    levels: Vec<Level>,
}

enum Level {
    Transaction(vsql::Transaction<'static>),
    Savepoint(vsql::Savepoint<'static>),
}

// SAFETY: vsql::Connection is Send. The transaction and savepoints only refer
// to the connection, which they're moved with, and RawConnection isn't Sync.
unsafe impl Send for RawConnection {}

impl RawConnection {
    fn new(conn: vsql::Connection) -> RawConnection {
        RawConnection {
            conn: NonNull::from(Box::leak(Box::new(conn))),
            levels: Vec::new(),
        }
    }

    fn conn(&self) -> &vsql::Connection {
        // SAFETY: the connection is freed when self is dropped.
        unsafe { self.conn.as_ref() }
    }

    /// Starts a transaction, or a savepoint in the transaction.
    fn begin(&mut self) -> vsql::Result<()> {
        // SAFETY: the levels are dropped before the connection is freed.
        let conn: &'static vsql::Connection = unsafe { &*self.conn.as_ptr() };
        let level = match self.levels.last_mut() {
            None => Level::Transaction(conn.unchecked_transaction()?),
            Some(Level::Transaction(tx)) => Level::Savepoint(extend(tx.savepoint()?)),
            Some(Level::Savepoint(sp)) => Level::Savepoint(extend(sp.savepoint()?)),
        };
        self.levels.push(level);

        Ok(())
    }

    /// Commits or rolls back the transaction, or releases or rolls back to
    /// (and releases) the last savepoint.
    fn end(&mut self, commit: bool) -> vsql::Result<()> {
        match self.levels.pop().expect("a transaction is active") {
            Level::Transaction(tx) if commit => tx.commit(),
            Level::Transaction(tx) => tx.rollback(),
            Level::Savepoint(sp) if commit => sp.commit(),
            // A savepoint that's finished is rolled back to and released.
            Level::Savepoint(sp) => sp.finish(),
        }
    }
}

/// A savepoint that refers to the connection, rather than to the transaction
/// or savepoint it's in.
fn extend(sp: vsql::Savepoint<'_>) -> vsql::Savepoint<'static> {
    // SAFETY: a savepoint only refers to the connection (which is 'static
    // above), and it's ended before the transaction or savepoint it's in.
    unsafe { std::mem::transmute::<vsql::Savepoint<'_>, vsql::Savepoint<'static>>(sp) }
}

impl Drop for RawConnection {
    fn drop(&mut self) {
        // The last savepoint first.
        while self.levels.pop().is_some() {}
        // SAFETY: nothing refers to the connection now.
        drop(unsafe { Box::from_raw(self.conn.as_ptr()) });
    }
}

/// The transaction manager of a [`VsqlConnection`], which starts a vsql
/// transaction, and a savepoint for a transaction in a transaction.
#[derive(Debug, Default)]
pub struct VsqlTransactionManager {
    status: TransactionManagerStatus,
}

impl VsqlTransactionManager {
    fn end(conn: &mut VsqlConnection, commit: bool) -> QueryResult<()> {
        let depth = conn
            .transaction_manager
            .status
            .transaction_depth()?
            .ok_or(Error::NotInTransaction)?;
        conn.instrumentation.on_connection_event(if commit {
            InstrumentationEvent::commit_transaction(depth)
        } else {
            InstrumentationEvent::rollback_transaction(depth)
        });
        // vsql ends the transaction (or savepoint) even if it fails.
        let result = conn.raw.end(commit).map_err(error);
        conn.transaction_manager
            .status
            .transaction_state()?
            .change_transaction_depth(TransactionDepthChange::DecreaseDepth)?;

        result
    }
}

impl TransactionManager<VsqlConnection> for VsqlTransactionManager {
    type TransactionStateData = Self;

    fn begin_transaction(conn: &mut VsqlConnection) -> QueryResult<()> {
        let depth = conn.transaction_manager.status.transaction_depth()?;
        conn.instrumentation
            .on_connection_event(InstrumentationEvent::begin_transaction(
                NonZeroU32::MIN.saturating_add(depth.map_or(0, NonZeroU32::get)),
            ));
        conn.raw.begin().map_err(error)?;
        conn.transaction_manager
            .status
            .transaction_state()?
            .change_transaction_depth(TransactionDepthChange::IncreaseDepth)
    }

    fn rollback_transaction(conn: &mut VsqlConnection) -> QueryResult<()> {
        VsqlTransactionManager::end(conn, false)
    }

    fn commit_transaction(conn: &mut VsqlConnection) -> QueryResult<()> {
        VsqlTransactionManager::end(conn, true)
    }

    fn transaction_manager_status_mut(conn: &mut VsqlConnection) -> &mut TransactionManagerStatus {
        &mut conn.transaction_manager.status
    }
}

/// A row of a query.
#[derive(Debug)]
pub struct VsqlRow(vsql::Row);

impl RowSealed for VsqlRow {}

impl<'a> Row<'a, Vsql> for VsqlRow {
    type Field<'f>
        = VsqlField<'f>
    where
        'a: 'f,
        Self: 'f;
    type InnerPartialRow = Self;

    fn field_count(&self) -> usize {
        self.0.len()
    }

    fn get<'b, I>(&'b self, idx: I) -> Option<VsqlField<'b>>
    where
        'a: 'b,
        Self: RowIndex<I>,
    {
        let index = self.idx(idx)?;
        Some(VsqlField {
            row: &self.0,
            index,
        })
    }

    fn partial_row(&self, range: Range<usize>) -> PartialRow<'_, Self> {
        PartialRow::new(self, range)
    }
}

impl RowIndex<usize> for VsqlRow {
    fn idx(&self, idx: usize) -> Option<usize> {
        (idx < self.0.len()).then_some(idx)
    }
}

/// A column with the name, or the upper case name if the name doesn't have an
/// upper case letter (see [`Vsql`]).
impl<'a> RowIndex<&'a str> for VsqlRow {
    fn idx(&self, name: &'a str) -> Option<usize> {
        let columns = self.0.columns();
        let upper = name.to_uppercase();
        columns.iter().position(|c| c.name() == name).or_else(|| {
            columns
                .iter()
                .position(|c| !name.chars().any(char::is_uppercase) && c.name() == upper)
        })
    }
}

/// A column of a [`VsqlRow`].
#[derive(Debug)]
pub struct VsqlField<'a> {
    row: &'a vsql::Row,
    index: usize,
}

impl<'a> Field<'a, Vsql> for VsqlField<'a> {
    fn field_name(&self) -> Option<&str> {
        Some(self.row.columns()[self.index].name())
    }

    /// The value, or None for NULL.
    fn value(&self) -> Option<&Value> {
        match self.row.get_ref(self.index) {
            Ok(Value::Null) | Err(_) => None,
            Ok(value) => Some(value),
        }
    }
}

/// The kinds of errors that have a SQLSTATE.
const ERROR_KINDS: [(&str, DatabaseErrorKind); 6] = [
    ("23505", DatabaseErrorKind::UniqueViolation),
    ("23503", DatabaseErrorKind::ForeignKeyViolation),
    ("23502", DatabaseErrorKind::NotNullViolation),
    ("23514", DatabaseErrorKind::CheckViolation),
    ("40001", DatabaseErrorKind::SerializationFailure),
    ("25006", DatabaseErrorKind::ReadOnlyTransaction),
];

/// An error from vsql, as a [`Error::DatabaseError`].
pub(crate) fn error(e: vsql::Error) -> Error {
    let kind = ERROR_KINDS
        .iter()
        .find(|(sqlstate, _)| e.sqlstate() == Some(sqlstate))
        .map_or(DatabaseErrorKind::Unknown, |(_, kind)| *kind);
    let message = match &e {
        vsql::Error::Sql { message, .. } => message.clone(),
        e => e.to_string(),
    };

    Error::DatabaseError(kind, Box::new(ErrorInformation { message, error: e }))
}

/// The message, SQLSTATE and diagnostics of a vsql error.
struct ErrorInformation {
    message: String,
    error: vsql::Error,
}

impl ErrorInformation {
    fn diagnostic(&self, f: impl Fn(&vsql::Diagnostics) -> &Option<String>) -> Option<&str> {
        self.error.diagnostics().and_then(|d| f(d).as_deref())
    }
}

impl DatabaseErrorInformation for ErrorInformation {
    fn message(&self) -> &str {
        &self.message
    }

    fn details(&self) -> Option<&str> {
        None
    }

    fn hint(&self) -> Option<&str> {
        None
    }

    fn table_name(&self) -> Option<&str> {
        self.diagnostic(|d| &d.table_name)
    }

    fn column_name(&self) -> Option<&str> {
        self.diagnostic(|d| &d.column_name)
    }

    fn constraint_name(&self) -> Option<&str> {
        self.diagnostic(|d| &d.constraint_name)
    }

    fn statement_position(&self) -> Option<i32> {
        None
    }

    fn sqlstate(&self) -> Option<SqlState> {
        self.error.sqlstate()?.parse().ok()
    }
}
