//! The [`Vsql`] backend.

use diesel::backend::sql_dialect;
use diesel::backend::{Backend, DieselReserveSpecialization, SqlDialect, TrustedBackend};
use diesel::query_builder::BindCollector;
use diesel::serialize::{IsNull, Output, ToSql};
use diesel::sql_types::{HasSqlType, TypeMetadata};
use diesel::QueryResult;
use vsql::Value;

use crate::query_builder::VsqlQueryBuilder;

/// The vsql backend.
///
/// A parameter is a `?`, and identifiers are quoted with double quotes. An
/// identifier that doesn't have an upper case letter (such as the names in a
/// `table!`) is upper cased, which is the name that an identifier that isn't
/// quoted has in vsql (so `users` in a `table!` is the table that
/// `CREATE TABLE users (...)` creates). A name with an upper case letter
/// (such as `#[sql_name = "MyTable"]`) is used as it is.
///
/// vsql doesn't have `RETURNING`, `ON CONFLICT` or window functions, so
/// those parts of the query builder can't be used. `DEFAULT` in `VALUES`,
/// `DEFAULT VALUES` and inserting many rows in one `INSERT` can.
#[derive(Debug, Copy, Clone, Hash, PartialEq, Eq, Default)]
pub struct Vsql;

impl Backend for Vsql {
    type QueryBuilder = VsqlQueryBuilder;
    type RawValue<'a> = &'a Value;
    type BindCollector<'a> = VsqlBindCollector;
}

/// The SQL type of a parameter, which is the type metadata of the [`Vsql`]
/// backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum VsqlType {
    Boolean,
    SmallInt,
    Integer,
    BigInt,
    Real,
    DoublePrecision,
    Numeric,
    Text,
    Binary,
    Date,
    Time,
    Timestamp,
    TimestampWithTimeZone,
    Interval,
}

impl TypeMetadata for Vsql {
    type TypeMetadata = VsqlType;
    type MetadataLookup = ();
}

impl SqlDialect for Vsql {
    type ReturningClause = sql_dialect::returning_clause::DoesNotSupportReturningClause;
    type OnConflictClause = sql_dialect::on_conflict_clause::DoesNotSupportOnConflictClause;
    type InsertWithDefaultKeyword = sql_dialect::default_keyword_for_insert::IsoSqlDefaultKeyword;
    type BatchInsertSupport = sql_dialect::batch_insert_support::PostgresLikeBatchInsertSupport;
    type BatchUpdateSupport = sql_dialect::batch_update_support::DoesNotSupportBatchUpdate;
    type ConcatClause = sql_dialect::concat_clause::ConcatWithPipesClause;
    type DefaultValueClauseForInsert = sql_dialect::default_value_clause::AnsiDefaultValueClause;
    type EmptyFromClauseSyntax = sql_dialect::from_clause_syntax::AnsiSqlFromClauseSyntax;
    type ExistsSyntax = sql_dialect::exists_syntax::AnsiSqlExistsSyntax;
    type ArrayComparison = sql_dialect::array_comparison::AnsiSqlArrayComparison;
    type SelectStatementSyntax = sql_dialect::select_statement_syntax::AnsiSqlSelectStatement;
    type AliasSyntax = sql_dialect::alias_syntax::AsAliasSyntax;
    type WindowFrameClauseGroupSupport =
        sql_dialect::window_frame_clause_group_support::NoGroupWindowFrameUnit;
    type WindowFrameExclusionSupport =
        sql_dialect::window_frame_exclusion_support::NoFrameFrameExclusionSupport;
    type AggregateFunctionExpressions =
        sql_dialect::aggregate_function_expressions::NoAggregateFunctionExpressions;
    type BuiltInWindowFunctionRequireOrder =
        sql_dialect::built_in_window_function_require_order::NoOrderRequired;
    type SqlFunctionParameterNotation =
        sql_dialect::sql_function_parameter_notation::PositionalNotationOnly;
}

impl DieselReserveSpecialization for Vsql {}
impl TrustedBackend for Vsql {}

/// Collects the parameters of a query as [`vsql::Value`]s.
///
/// A [`ToSql`] implementation for the [`Vsql`] backend sets the value with
/// [`Output::set_value`]:
///
/// ```
/// use diesel::serialize::{self, IsNull, Output, ToSql};
/// use diesel::sql_types::Text;
/// use vsql_diesel::Vsql;
///
/// #[derive(Debug)]
/// struct Name(String);
///
/// impl ToSql<Text, Vsql> for Name {
///     fn to_sql<'b>(&'b self, out: &mut Output<'b, '_, Vsql>) -> serialize::Result {
///         out.set_value(vsql::Value::Text(self.0.clone()));
///         Ok(IsNull::No)
///     }
/// }
/// ```
#[derive(Debug, Default)]
pub struct VsqlBindCollector {
    pub(crate) binds: Vec<Value>,
}

impl<'a> BindCollector<'a, Vsql> for VsqlBindCollector {
    type Buffer = Value;

    fn push_bound_value<T, U>(&mut self, bind: &'a U, metadata_lookup: &mut ()) -> QueryResult<()>
    where
        Vsql: HasSqlType<T>,
        U: ToSql<T, Vsql> + ?Sized + 'a,
    {
        let mut out = Output::new(Value::Null, metadata_lookup);
        let is_null = bind
            .to_sql(&mut out)
            .map_err(diesel::result::Error::SerializationError)?;
        self.binds.push(match is_null {
            IsNull::No => out.into_inner(),
            IsNull::Yes => Value::Null,
        });

        Ok(())
    }

    fn push_null_value(&mut self, _: VsqlType) -> QueryResult<()> {
        self.binds.push(Value::Null);

        Ok(())
    }
}
