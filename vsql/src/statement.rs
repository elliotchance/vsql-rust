use std::cell::OnceCell;
use std::marker::PhantomData;
use std::ops::{Deref, DerefMut};
use std::sync::Arc;

use vsql_sys::*;

use crate::connection::Connection;
use crate::error::{Error, Result};
use crate::params::{self, Arg, NamedParams, Params};
use crate::raw;
use crate::read_param;
use crate::sql;
use crate::types::{self, FromSql, FromSqlError, Kind, Type, Value};

mod rowset;
mod streaming;

use rowset::Rowset;
pub use streaming::{ColumnReader, StreamingRow, StreamingRows};

/// A prepared statement, see [`Connection::prepare`]. It can be executed
/// many times, with different parameters.
pub struct Statement<'conn> {
    conn: &'conn Connection,
    stmt: SQLHSTMT,
    // Described the first time they're needed.
    columns: OnceCell<Vec<Column>>,
    named: Option<NamedParams>,
}

impl<'conn> Statement<'conn> {
    pub(crate) fn new(conn: &'conn Connection) -> Result<Statement<'conn>> {
        Ok(Statement {
            conn,
            stmt: raw::alloc_stmt(conn.dbc())?,
            columns: OnceCell::new(),
            named: None,
        })
    }

    /// A statement that was already prepared from the SQL (by a statement
    /// that's been put in the cache). Its named parameters, if it has any, are
    /// found in the SQL again.
    pub(crate) fn from_handle(
        conn: &'conn Connection,
        stmt: SQLHSTMT,
        sql: &str,
    ) -> Statement<'conn> {
        Statement {
            conn,
            stmt,
            columns: OnceCell::new(),
            named: NamedParams::parse(&sql::remove_dash_comments(sql)).map(|(_, named)| named),
        }
    }

    pub(crate) fn prepare_sql(&mut self, sql: &str) -> Result<()> {
        let sql = sql::remove_dash_comments(sql);
        match NamedParams::parse(&sql) {
            Some((sql, named)) => {
                raw::prepare(self.stmt, &sql)?;
                self.named = Some(named);
                Ok(())
            }
            None => raw::prepare(self.stmt, &sql),
        }
    }

    fn run<P: Params>(&mut self, params: P) -> Result<()> {
        let names = params.names();
        let expected = self.parameter_count();
        let stmt = self.stmt;
        let named = self.named.as_ref();
        params.with_args(|args| {
            // Positional values are one for each parameter (a name is one
            // parameter, however many times it's used).
            if names.is_none() && args.len() != expected {
                return Err(Error::InvalidParameterCount(args.len(), expected));
            }
            // One for each `?` given to libvsql.
            let args = bind(named, names, args)?;
            // A parameter that's read from a reader is given in pieces when
            // the statement executes, with its index in streams.
            let mut streams = Vec::new();
            let mut params = Vec::with_capacity(args.len());
            for (i, arg) in args.iter().enumerate() {
                params.push(match arg {
                    Arg::Value(v) => v.to_param(i + 1)?,
                    Arg::Stream { binary, reader } => {
                        streams.push(*reader);
                        types::stream_param(*binary, streams.len() - 1)
                    }
                });
            }

            raw::execute(stmt, &mut params, &mut |number, data| {
                read_param::send(streams[number], &mut |piece| data.put(piece))
            })
        })
    }

    /// Executes the statement, with a `?` or `:name` for each of the
    /// parameters, and returns the number of rows that it changed.
    ///
    /// A query (a statement with columns, such as a SELECT) is
    /// [`Error::ExecuteReturnedResults`] and isn't executed, see
    /// [`query`](Statement::query).
    pub fn execute<P: Params>(&mut self, params: P) -> Result<usize> {
        // A query isn't executed, since its rows would be thrown away.
        if raw::num_result_cols(self.stmt)? > 0 {
            return Err(Error::ExecuteReturnedResults);
        }
        self.run(params)?;
        raw::row_count(self.stmt)
    }

    /// Executes the query, with a `?` or `:name` for each of the parameters.
    /// The rows are
    /// an iterator, and the cursor is closed (which commits the statement,
    /// unless it's in a transaction) when they're dropped. A statement that
    /// isn't a query (such as an INSERT) is executed, and has no rows.
    ///
    /// ```
    /// # fn main() -> vsql::Result<()> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// let mut stmt = conn.prepare("VALUES ROW(1, 'a'), ROW(2, 'b')")?;
    /// for row in stmt.query(())? {
    ///     let row = row?;
    ///     let x: i64 = row.get(0)?;
    ///     let y: String = row.get(1)?;
    ///     println!("{x} {y}");
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn query<P: Params>(&mut self, params: P) -> Result<Rows<'_>> {
        self.run(params)?;

        Rows::new(self.stmt)
    }

    /// Executes the query, like [`query`](Statement::query), but nothing is
    /// read until it's asked for: each column of the current row is read when
    /// it's got (see [`StreamingRow::get`]), and a large value can be read in
    /// pieces as an `impl Read` (see [`StreamingRow::reader`]), so it's never
    /// all in memory in Rust.
    ///
    /// The rows are fetched one at a time, which is slower than
    /// [`query`](Statement::query) for many small rows.
    ///
    /// ```
    /// use std::io::Read;
    ///
    /// # fn main() -> vsql::Result<()> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// conn.execute("CREATE TABLE files (name VARCHAR(100), body BLOB)", ())?;
    /// conn.execute("INSERT INTO files (name, body) VALUES ('a.txt', X'616263')", ())?;
    ///
    /// let mut stmt = conn.prepare("SELECT name, body FROM files")?;
    /// let mut rows = stmt.query_streaming(())?;
    /// while let Some(mut row) = rows.next()? {
    ///     let name: String = row.get(0)?;
    ///     let mut body = Vec::new();
    ///     if let Some(mut reader) = row.reader(1)? {
    ///         reader.read_to_end(&mut body).unwrap();
    ///     }
    ///     assert_eq!((name.as_str(), body.as_slice()), ("a.txt", &b"abc"[..]));
    /// }
    /// # Ok(())
    /// # }
    /// ```
    pub fn query_streaming<P: Params>(&mut self, params: P) -> Result<StreamingRows<'_>> {
        self.run(params)?;

        StreamingRows::new(self.stmt)
    }

    /// The same as [`query`](Statement::query), but the rows own the
    /// statement, so they can be returned from a function.
    pub(crate) fn into_rows<P: Params>(mut self, params: P) -> Result<Rows<'conn>> {
        self.run(params)?;

        let mut rows = Rows::new(self.stmt)?;
        rows.owner = Some(self);
        Ok(rows)
    }

    /// Executes the query and maps each row with `f`.
    ///
    /// ```
    /// # fn main() -> vsql::Result<()> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// let mut stmt = conn.prepare("VALUES 1, 2, 3")?;
    /// let xs = stmt
    ///     .query_map((), |row| row.get::<_, i64>(0))?
    ///     .collect::<vsql::Result<Vec<_>>>()?;
    /// assert_eq!(xs, [1, 2, 3]);
    /// # Ok(())
    /// # }
    /// ```
    pub fn query_map<T, P, F>(&mut self, params: P, f: F) -> Result<MappedRows<'_, F>>
    where
        P: Params,
        F: FnMut(&Row) -> Result<T>,
    {
        Ok(MappedRows {
            rows: self.query(params)?,
            f,
        })
    }

    /// Executes the query and returns `f` of its first row, or
    /// [`Error::QueryReturnedNoRows`].
    pub fn query_row<T, P, F>(&mut self, params: P, f: F) -> Result<T>
    where
        P: Params,
        F: FnOnce(&Row) -> Result<T>,
    {
        let row = self.query(params)?.next();

        f(&row.unwrap_or(Err(Error::QueryReturnedNoRows))?)
    }

    /// Executes the query and returns `f` of its first row, or
    /// [`Error::QueryReturnedNoRows`]. `f` can return any error that a vsql
    /// [`Error`] converts into.
    pub fn query_row_and_then<T, E, P, F>(&mut self, params: P, f: F) -> Result<T, E>
    where
        P: Params,
        E: From<Error>,
        F: FnOnce(&Row) -> Result<T, E>,
    {
        match self.query(params)?.next().transpose()? {
            Some(row) => f(&row),
            None => Err(Error::QueryReturnedNoRows.into()),
        }
    }

    /// Executes the query and maps each row with `f`, which can return any
    /// error that a vsql [`Error`] converts into.
    ///
    /// ```
    /// #[derive(Debug)]
    /// enum MyError {
    ///     Vsql(vsql::Error),
    ///     Negative(i64),
    /// }
    ///
    /// impl From<vsql::Error> for MyError {
    ///     fn from(e: vsql::Error) -> MyError {
    ///         MyError::Vsql(e)
    ///     }
    /// }
    ///
    /// # fn main() -> Result<(), MyError> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// let mut stmt = conn.prepare("VALUES 1, -2, 3")?;
    /// let xs: Vec<Result<u64, MyError>> = stmt
    ///     .query_and_then((), |row| {
    ///         let x: i64 = row.get(0)?;
    ///         u64::try_from(x).map_err(|_| MyError::Negative(x))
    ///     })?
    ///     .collect();
    /// assert!(matches!(xs[1], Err(MyError::Negative(-2))));
    /// # Ok(())
    /// # }
    /// ```
    pub fn query_and_then<T, E, P, F>(&mut self, params: P, f: F) -> Result<AndThenRows<'_, F>>
    where
        P: Params,
        E: From<Error>,
        F: FnMut(&Row) -> Result<T, E>,
    {
        Ok(self.query(params)?.and_then(f))
    }

    /// Whether the query returns at least one row.
    ///
    /// ```
    /// # fn main() -> vsql::Result<()> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// conn.execute("CREATE TABLE foo (x INTEGER)", ())?;
    /// conn.execute("INSERT INTO foo (x) VALUES (1)", ())?;
    /// let mut stmt = conn.prepare("SELECT * FROM foo WHERE x = ?")?;
    /// assert!(stmt.exists([1])?);
    /// assert!(!stmt.exists([2])?);
    /// # Ok(())
    /// # }
    /// ```
    pub fn exists<P: Params>(&mut self, params: P) -> Result<bool> {
        Ok(self.query(params)?.next().transpose()?.is_some())
    }

    /// The number of parameters of the statement: each `?`, and each name
    /// (however many times it's used).
    ///
    /// ```
    /// # fn main() -> vsql::Result<()> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// let stmt = conn.prepare("VALUES CAST(? AS INTEGER) + CAST(? AS INTEGER)")?;
    /// assert_eq!(stmt.parameter_count(), 2);
    /// # Ok(())
    /// # }
    /// ```
    pub fn parameter_count(&self) -> usize {
        if let Some(named) = &self.named {
            return named.len();
        }
        raw::num_params(self.stmt).unwrap_or(0)
    }

    /// The columns of the statement's rows, which are known before it's
    /// executed. A statement that isn't a query has no columns.
    ///
    /// ```
    /// # fn main() -> vsql::Result<()> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// conn.execute("CREATE TABLE foo (x INTEGER NOT NULL, y VARCHAR(10))", ())?;
    /// let stmt = conn.prepare("SELECT x, y FROM foo")?;
    /// assert_eq!(stmt.column_count(), 2);
    /// assert_eq!(stmt.column_names(), ["X", "Y"]);
    /// assert_eq!(stmt.column_index("y")?, 1);
    /// assert_eq!(stmt.columns()[1].ty(), vsql::Type::CharacterVarying);
    /// assert!(!stmt.columns()[0].is_nullable());
    /// # Ok(())
    /// # }
    /// ```
    pub fn columns(&self) -> &[Column] {
        self.columns.get_or_init(|| {
            let n = raw::num_result_cols(self.stmt).unwrap_or(0);
            (1..=n)
                .map_while(|i| Column::describe(self.stmt, i).ok())
                .collect()
        })
    }

    /// The number of columns of the statement's rows (0 for a statement that
    /// isn't a query).
    pub fn column_count(&self) -> usize {
        self.columns().len()
    }

    /// The names of the columns. Names that weren't quoted are upper case.
    pub fn column_names(&self) -> Vec<&str> {
        self.columns().iter().map(Column::name).collect()
    }

    /// The name of a column (starting at 0), or
    /// [`Error::InvalidColumnIndex`].
    pub fn column_name(&self, index: usize) -> Result<&str> {
        let columns = self.columns();
        Ok(columns[index.index(columns)?].name())
    }

    /// The index (starting at 0) of the column with a name (ignoring ASCII
    /// case), or [`Error::InvalidColumnName`].
    pub fn column_index(&self, name: &str) -> Result<usize> {
        name.index(self.columns())
    }

    /// The connection of the statement.
    pub fn connection(&self) -> &'conn Connection {
        self.conn
    }

    /// The columns of the statement's result, which are known once it's
    /// prepared.
    pub(crate) fn describe(&self) -> Result<Vec<Column>> {
        (1..=raw::num_result_cols(self.stmt)?)
            .map(|i| Column::describe(self.stmt, i))
            .collect()
    }

    /// The result set of a catalog routine (such as SQLTables), which `f`
    /// executes with the statement's handle.
    pub(crate) fn query_catalog<F>(&mut self, f: F) -> Result<Rows<'_>>
    where
        F: FnOnce(SQLHSTMT) -> Result<()>,
    {
        f(self.stmt)?;

        Rows::new(self.stmt)
    }
}

/// The argument of each `?` given to libvsql, from the arguments of the
/// parameters (and their names, if they're named).
fn bind<'a>(
    named: Option<&NamedParams>,
    names: Option<Vec<String>>,
    args: Vec<Arg<'a>>,
) -> Result<Vec<Arg<'a>>> {
    match (named, names) {
        (Some(named), names) => named.bind(names, args),
        (None, Some(names)) => match names.first() {
            Some(name) => Err(Error::InvalidParameterName(
                params::strip_colon(name).to_string(),
            )),
            None => Ok(args),
        },
        (None, None) => Ok(args),
    }
}

impl std::fmt::Debug for Statement<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Statement").finish_non_exhaustive()
    }
}

impl Statement<'_> {
    /// Prepares and executes a statement without parameters, for
    /// [`Connection::execute_batch`]. The rows of a query are thrown away.
    pub(crate) fn execute_ignoring_rows(&mut self, sql: &str) -> Result<()> {
        self.prepare_sql(sql)?;
        self.run(())?;
        if raw::num_result_cols(self.stmt)? > 0 {
            raw::close_cursor(self.stmt)?;
        }

        Ok(())
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        let _ = raw::free_handle(SQL_HANDLE_STMT, self.stmt);
    }
}

/// A statement from the connection's cache, see
/// [`Connection::prepare_cached`]. It dereferences to the [`Statement`], and
/// goes back into the cache when it's dropped.
#[derive(Debug)]
pub struct CachedStatement<'conn> {
    sql: String,
    // None after it's discarded.
    stmt: Option<Statement<'conn>>,
}

impl<'conn> CachedStatement<'conn> {
    pub(crate) fn new(sql: String, stmt: Statement<'conn>) -> CachedStatement<'conn> {
        CachedStatement {
            sql,
            stmt: Some(stmt),
        }
    }

    /// Frees the statement instead of putting it back into the cache.
    pub fn discard(mut self) {
        self.stmt = None;
    }
}

impl<'conn> Deref for CachedStatement<'conn> {
    type Target = Statement<'conn>;

    fn deref(&self) -> &Statement<'conn> {
        self.stmt.as_ref().expect("the statement was discarded")
    }
}

impl<'conn> DerefMut for CachedStatement<'conn> {
    fn deref_mut(&mut self) -> &mut Statement<'conn> {
        self.stmt.as_mut().expect("the statement was discarded")
    }
}

impl Drop for CachedStatement<'_> {
    fn drop(&mut self) {
        if let Some(stmt) = self.stmt.take() {
            let (conn, handle) = (stmt.conn, stmt.stmt);
            // The handle belongs to the cache now.
            std::mem::forget(stmt);
            // Rows that were leaked (with mem::forget) didn't close the cursor.
            let _ = raw::reset(handle);
            conn.cache_statement(std::mem::take(&mut self.sql), handle);
        }
    }
}

/// A column of a query's rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Column {
    name: String,
    ty: Type,
    nullable: bool,
    size: i32,
    digits: i16,
}

impl Column {
    /// Describes a column (starting at 1) of a statement.
    pub(crate) fn describe(stmt: SQLHSTMT, n: usize) -> Result<Column> {
        let d = raw::describe_col(stmt, n)?;
        Ok(Column {
            name: d.name,
            ty: Type::from_code(d.data_type),
            nullable: d.nullable != SQL_NO_NULLS,
            size: d.column_size,
            digits: d.decimal_digits,
        })
    }

    /// The value of the column (at index) from its string.
    pub(crate) fn parse(&self, index: usize, s: String) -> Result<Value> {
        Value::parse(s, self.ty).map_err(|e| self.conversion_error(index, e))
    }

    /// The error for a value of the column (at index) that can't be converted.
    fn conversion_error(&self, index: usize, source: FromSqlError) -> Error {
        Error::FromSqlConversion {
            index,
            name: self.name.clone(),
            ty: self.ty,
            source,
        }
    }

    /// The name of the column. Names that weren't quoted are upper case.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The SQL type of the column.
    pub fn ty(&self) -> Type {
        self.ty
    }

    /// Whether the column can be NULL.
    pub fn is_nullable(&self) -> bool {
        self.nullable
    }

    /// The maximum number of characters of a CHARACTER, CHARACTER VARYING or
    /// CHARACTER LARGE OBJECT, or octets of a BINARY, BINARY VARYING or BINARY
    /// LARGE OBJECT.
    pub fn length(&self) -> Option<usize> {
        // A large object without a length has the largest size.
        if self.size <= 0 || self.size == i32::MAX {
            return None;
        }
        match self.ty {
            // The size is in octets, with 4 for each character.
            Type::Character | Type::CharacterVarying | Type::CharacterLargeObject => {
                Some(self.size as usize / 4)
            }
            Type::Binary | Type::BinaryVarying | Type::BinaryLargeObject => {
                Some(self.size as usize)
            }
            _ => None,
        }
    }

    /// The precision and scale of a DECIMAL or NUMERIC.
    pub fn precision_scale(&self) -> Option<(u32, u32)> {
        match self.ty {
            Type::Decimal | Type::Numeric => Some((self.size as u32, self.digits as u32)),
            _ => None,
        }
    }
}

/// The rows of a query, see [`Statement::query`]. The cursor is closed when
/// they're dropped (or after the last row).
///
/// The rows are fetched from vsql up to 100 at a time, unless the query has a
/// column that can be very large (a CHARACTER LARGE OBJECT or BINARY LARGE
/// OBJECT without a small length), which is fetched a row at a time.
pub struct Rows<'stmt> {
    stmt: SQLHSTMT,
    columns: Arc<[Column]>,
    kinds: Vec<Kind>,
    buf: Vec<u8>,
    // The bound columns, unless the rows are fetched one at a time.
    rowset: Option<Rowset>,
    open: bool,
    // The statement, when the rows own it (see Connection::query). It's
    // dropped (and freed) after the cursor is closed.
    owner: Option<Statement<'stmt>>,
    _stmt: PhantomData<&'stmt mut ()>,
}

impl<'stmt> Rows<'stmt> {
    fn new(stmt: SQLHSTMT) -> Result<Rows<'stmt>> {
        let mut rows = Rows {
            stmt,
            columns: Arc::new([]),
            kinds: Vec::new(),
            buf: Vec::new(),
            rowset: None,
            open: true,
            owner: None,
            _stmt: PhantomData,
        };

        // Dropped if it fails, which closes the cursor.
        let n = raw::num_result_cols(stmt)?;
        // A statement that isn't a query (such as an INSERT) has no columns
        // and no cursor, so it has no rows.
        if n == 0 {
            rows.open = false;
            return Ok(rows);
        }
        let mut columns = Vec::with_capacity(n);
        for i in 1..=n {
            columns.push(Column::describe(stmt, i)?);
        }
        rows.kinds = columns.iter().map(|c| Kind::of(c.ty)).collect();
        rows.columns = columns.into();

        // The rows are fetched a rowset at a time, unless a column can't be
        // bound. The columns are unbound when the rows are closed.
        if let Some(rowset) = Rowset::new(&rows.columns, &rows.kinds) {
            rows.rowset.insert(rowset).bind(stmt)?;
        }

        Ok(rows)
    }

    /// The columns of the rows.
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// The names of the columns.
    pub fn column_names(&self) -> Vec<&str> {
        self.columns.iter().map(Column::name).collect()
    }

    /// Maps each row with `f`.
    ///
    /// ```
    /// # fn main() -> vsql::Result<()> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// let mut stmt = conn.prepare("VALUES 1, 2, 3")?;
    /// let rows = stmt.query(())?;
    /// let xs = rows
    ///     .mapped(|row| row.get::<_, i64>(0))
    ///     .collect::<vsql::Result<Vec<_>>>()?;
    /// assert_eq!(xs, [1, 2, 3]);
    /// # Ok(())
    /// # }
    /// ```
    pub fn mapped<T, F>(self, f: F) -> MappedRows<'stmt, F>
    where
        F: FnMut(&Row) -> Result<T>,
    {
        MappedRows { rows: self, f }
    }

    /// Maps each row with `f`, which can return any error that a vsql
    /// [`Error`] converts into (see [`Statement::query_and_then`]).
    pub fn and_then<T, E, F>(self, f: F) -> AndThenRows<'stmt, F>
    where
        E: From<Error>,
        F: FnMut(&Row) -> Result<T, E>,
    {
        AndThenRows { rows: self, f }
    }

    fn close(&mut self) -> Result<()> {
        if !self.open {
            return Ok(());
        }
        self.open = false;
        let result = raw::close_cursor(self.stmt);
        if self.rowset.take().is_some() {
            raw::unbind_cols(self.stmt)?;
        }

        result
    }

    fn fetch(&mut self) -> Result<Option<Row>> {
        if !self.open {
            return Ok(None);
        }
        if let Some(rowset) = &mut self.rowset {
            return match rowset.next(self.stmt, &self.columns)? {
                Some(values) => Ok(Some(Row {
                    values,
                    columns: Arc::clone(&self.columns),
                })),
                None => self.close().map(|()| None),
            };
        }
        if !raw::fetch(self.stmt)? {
            self.close()?;
            return Ok(None);
        }

        let mut values = Vec::with_capacity(self.columns.len());
        for (i, (column, kind)) in self.columns.iter().zip(&self.kinds).enumerate() {
            values.push(read_value(self.stmt, i, column, *kind, &mut self.buf)?);
        }

        Ok(Some(Row {
            values,
            columns: Arc::clone(&self.columns),
        }))
    }
}

/// Reads a column (starting at 0) of the fetched row with SQLGetData.
fn read_value(
    stmt: SQLHSTMT,
    i: usize,
    column: &Column,
    kind: Kind,
    buf: &mut Vec<u8>,
) -> Result<Value> {
    let n = i + 1;
    let value = match kind {
        Kind::Integer => raw::get_i64(stmt, n)?.map(Value::Integer),
        Kind::Double => raw::get_f64(stmt, n)?.map(Value::Double),
        Kind::Real => raw::get_f32(stmt, n)?.map(|f| Value::Double(f64::from(f))),
        Kind::Binary => raw::get_binary(stmt, n)?.map(Value::Binary),
        Kind::Text => match raw::get_string(stmt, n, buf)? {
            Some(s) => Some(column.parse(i, s)?),
            None => None,
        },
    };

    Ok(value.unwrap_or(Value::Null))
}

impl std::fmt::Debug for Rows<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Rows")
            .field("columns", &self.columns)
            .finish_non_exhaustive()
    }
}

impl Iterator for Rows<'_> {
    type Item = Result<Row>;

    fn next(&mut self) -> Option<Result<Row>> {
        match self.fetch() {
            Ok(row) => row.map(Ok),
            Err(e) => {
                // The rows end after an error.
                let _ = self.close();
                Some(Err(e))
            }
        }
    }
}

impl Drop for Rows<'_> {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

/// The rows of a query mapped by a function, see [`Statement::query_map`].
pub struct MappedRows<'stmt, F> {
    rows: Rows<'stmt>,
    f: F,
}

impl<T, F> Iterator for MappedRows<'_, F>
where
    F: FnMut(&Row) -> Result<T>,
{
    type Item = Result<T>;

    fn next(&mut self) -> Option<Result<T>> {
        let f = &mut self.f;
        self.rows.next().map(|row| row.and_then(|row| f(&row)))
    }
}

/// The rows of a query mapped by a function that can return any error that a
/// vsql [`Error`] converts into, see [`Statement::query_and_then`].
pub struct AndThenRows<'stmt, F> {
    rows: Rows<'stmt>,
    f: F,
}

impl<T, E, F> Iterator for AndThenRows<'_, F>
where
    E: From<Error>,
    F: FnMut(&Row) -> Result<T, E>,
{
    type Item = Result<T, E>;

    fn next(&mut self) -> Option<Result<T, E>> {
        let f = &mut self.f;
        self.rows
            .next()
            .map(|row| row.map_err(E::from).and_then(|row| f(&row)))
    }
}

/// A row of a query.
#[derive(Debug, Clone)]
pub struct Row {
    values: Vec<Value>,
    columns: Arc<[Column]>,
}

impl Row {
    /// The value of a column (by its index, starting at 0, or its name) as
    /// `T`. NULL is only a `T` that's an `Option`.
    ///
    /// ```
    /// # fn main() -> vsql::Result<()> {
    /// let conn = vsql::Connection::open_in_memory()?;
    /// conn.query_row("VALUES ROW(1, CAST(NULL AS INTEGER))", (), |row| {
    ///     let x: i64 = row.get(0)?;
    ///     let y: Option<i64> = row.get("COL2")?;
    ///     assert_eq!((x, y), (1, None));
    ///     Ok(())
    /// })
    /// # }
    /// ```
    pub fn get<I: RowIndex, T: FromSql>(&self, index: I) -> Result<T> {
        let i = index.index(&self.columns)?;

        T::from_sql(&self.values[i]).map_err(|e| self.columns[i].conversion_error(i, e))
    }

    /// The value of a column (by its index, starting at 0, or its name).
    pub fn get_ref<I: RowIndex>(&self, index: I) -> Result<&Value> {
        Ok(&self.values[index.index(&self.columns)?])
    }

    /// The columns of the row.
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }

    /// The number of columns.
    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    /// The values of the columns.
    pub fn into_values(self) -> Vec<Value> {
        self.values
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for usize {}
    impl Sealed for str {}
    impl Sealed for String {}
    impl<T: Sealed + ?Sized> Sealed for &T {}
}

/// The index of a column: its index (starting at 0), or its name as a `&str` or
/// `String`. A name that's the same as a column's name is that column,
/// otherwise it's the first column with the name ignoring ASCII case (so `"x"`
/// is the column `X`).
pub trait RowIndex: sealed::Sealed {
    #[doc(hidden)]
    fn index(&self, columns: &[Column]) -> Result<usize>;
}

impl RowIndex for usize {
    fn index(&self, columns: &[Column]) -> Result<usize> {
        if *self < columns.len() {
            Ok(*self)
        } else {
            Err(Error::InvalidColumnIndex(*self))
        }
    }
}

impl RowIndex for str {
    fn index(&self, columns: &[Column]) -> Result<usize> {
        columns
            .iter()
            .position(|c| c.name == *self)
            .or_else(|| {
                columns
                    .iter()
                    .position(|c| c.name.eq_ignore_ascii_case(self))
            })
            .ok_or_else(|| Error::InvalidColumnName(self.to_string()))
    }
}

impl RowIndex for String {
    fn index(&self, columns: &[Column]) -> Result<usize> {
        self.as_str().index(columns)
    }
}

impl<T: RowIndex + ?Sized> RowIndex for &T {
    fn index(&self, columns: &[Column]) -> Result<usize> {
        (**self).index(columns)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_end_after_an_error() {
        let _conn = Connection::open_in_memory().unwrap();
        // A statement handle that was never allocated, so fetching fails.
        let mut rows = Rows {
            stmt: 999_999,
            columns: Arc::new([]),
            kinds: Vec::new(),
            buf: Vec::new(),
            rowset: None,
            open: true,
            owner: None,
            _stmt: PhantomData,
        };
        assert!(matches!(rows.next(), Some(Err(Error::Sql { .. }))));
        assert!(rows.next().is_none());
    }
}
