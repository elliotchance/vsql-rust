use std::sync::Arc;

use sqlx_core::column::{Column, ColumnIndex};
use sqlx_core::row::Row;
use sqlx_core::sql_str::SqlStr;
use sqlx_core::statement::Statement;
use sqlx_core::{Either, Error};

use crate::types::{VsqlArguments, VsqlTypeInfo, VsqlValueRef};
use crate::Vsql;

/// A column of a query's result.
#[derive(Debug, Clone)]
pub struct VsqlColumn {
    pub(crate) name: String,
    pub(crate) ordinal: usize,
    pub(crate) type_info: VsqlTypeInfo,
    pub(crate) nullable: bool,
}

impl VsqlColumn {
    /// Whether the column can be NULL.
    pub fn is_nullable(&self) -> bool {
        self.nullable
    }
}

impl Column for VsqlColumn {
    type Database = Vsql;

    fn ordinal(&self) -> usize {
        self.ordinal
    }

    /// The name of the column. Names that weren't quoted are upper case.
    fn name(&self) -> &str {
        &self.name
    }

    fn type_info(&self) -> &VsqlTypeInfo {
        &self.type_info
    }
}

/// The column with a name, or else the first one with the name ignoring ASCII
/// case (so `"x"` is the column `X`), the same as vsql's `Row::get`.
fn column_index(columns: &[VsqlColumn], name: &str) -> Result<usize, Error> {
    columns
        .iter()
        .position(|c| c.name == name)
        .or_else(|| {
            columns
                .iter()
                .position(|c| c.name.eq_ignore_ascii_case(name))
        })
        .ok_or_else(|| Error::ColumnNotFound(name.into()))
}

/// A row of a query's result.
#[derive(Debug)]
pub struct VsqlRow {
    values: Vec<vsql::Value>,
    columns: Arc<Vec<VsqlColumn>>,
}

impl VsqlRow {
    pub(crate) fn new(values: Vec<vsql::Value>, columns: Arc<Vec<VsqlColumn>>) -> VsqlRow {
        VsqlRow { values, columns }
    }
}

impl Row for VsqlRow {
    type Database = Vsql;

    fn columns(&self) -> &[VsqlColumn] {
        &self.columns
    }

    fn try_get_raw<I>(&self, index: I) -> Result<VsqlValueRef<'_>, Error>
    where
        I: ColumnIndex<Self>,
    {
        let index = index.index(self)?;
        Ok(VsqlValueRef::new(
            &self.values[index],
            &self.columns[index].type_info,
        ))
    }
}

impl ColumnIndex<VsqlRow> for &'_ str {
    fn index(&self, row: &VsqlRow) -> Result<usize, Error> {
        column_index(&row.columns, self)
    }
}

/// A prepared statement (see `Executor::prepare`). It's prepared again each
/// time it's executed.
#[derive(Debug, Clone)]
pub struct VsqlStatement {
    pub(crate) sql: SqlStr,
    pub(crate) parameters: usize,
    pub(crate) columns: Arc<Vec<VsqlColumn>>,
}

impl Statement for VsqlStatement {
    type Database = Vsql;

    fn into_sql(self) -> SqlStr {
        self.sql
    }

    fn sql(&self) -> &SqlStr {
        &self.sql
    }

    fn parameters(&self) -> Option<Either<&[VsqlTypeInfo], usize>> {
        Some(Either::Right(self.parameters))
    }

    fn columns(&self) -> &[VsqlColumn] {
        &self.columns
    }

    sqlx_core::impl_statement_query!(VsqlArguments);
}

impl ColumnIndex<VsqlStatement> for &'_ str {
    fn index(&self, statement: &VsqlStatement) -> Result<usize, Error> {
        column_index(&statement.columns, self)
    }
}

/// The result of a statement.
#[derive(Debug, Default)]
pub struct VsqlQueryResult {
    pub(crate) rows_affected: u64,
}

impl VsqlQueryResult {
    /// The number of rows that the statement inserted, updated or deleted (0
    /// for a query).
    pub fn rows_affected(&self) -> u64 {
        self.rows_affected
    }
}

impl Extend<VsqlQueryResult> for VsqlQueryResult {
    fn extend<T: IntoIterator<Item = VsqlQueryResult>>(&mut self, iter: T) {
        for result in iter {
            self.rows_affected += result.rows_affected;
        }
    }
}
