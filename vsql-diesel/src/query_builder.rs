//! The query builder of the [`Vsql`] backend.

use std::sync::Arc;

use diesel::query_builder::{
    AstPass, BoxedCloneLimitOffsetClause, BoxedLimitOffsetClause, IntoBoxedClause,
    IntoBoxedCloneClause, LimitClause, LimitOffsetClause, NoLimitClause, NoOffsetClause,
    OffsetClause, QueryBuilder, QueryFragment,
};
use diesel::QueryResult;
use vsql::Value;

use crate::backend::{Vsql, VsqlBindCollector};

/// Builds the SQL of a query for the [`Vsql`] backend.
#[derive(Debug, Default)]
pub struct VsqlQueryBuilder {
    sql: String,
}

impl VsqlQueryBuilder {
    /// A query builder with no SQL.
    pub fn new() -> Self {
        VsqlQueryBuilder::default()
    }
}

impl QueryBuilder<Vsql> for VsqlQueryBuilder {
    fn push_sql(&mut self, sql: &str) {
        self.sql.push_str(sql);
    }

    /// Quotes the identifier, which is upper cased if it doesn't have an upper
    /// case letter (see [`Vsql`]).
    fn push_identifier(&mut self, identifier: &str) -> QueryResult<()> {
        let name = if identifier.chars().any(char::is_uppercase) {
            identifier.to_string()
        } else {
            identifier.to_uppercase()
        };
        self.sql.push('"');
        self.sql.push_str(&name.replace('"', "\"\""));
        self.sql.push('"');

        Ok(())
    }

    fn push_bind_param(&mut self) {
        self.sql.push('?');
    }

    fn finish(self) -> String {
        self.sql
    }
}

// vsql doesn't allow a parameter for the number of rows of OFFSET or FETCH
// FIRST, so the number (which diesel binds) is put in the SQL.

/// The number of rows of a limit or offset, which is bound as a BIGINT.
fn rows(expr: &dyn QueryFragment<Vsql>) -> QueryResult<i64> {
    let mut collector = VsqlBindCollector::default();
    expr.collect_binds(&mut collector, &mut (), &Vsql)?;
    match collector.binds.as_slice() {
        [Value::Integer(n)] => Ok(*n),
        _ => Err(diesel::result::Error::QueryBuilderError(
            "the number of rows of a limit or offset must be an integer".into(),
        )),
    }
}

/// `OFFSET n ROWS FETCH FIRST m ROWS ONLY`, for the limit and offset that
/// there are.
fn walk_limit_offset(
    limit: Option<&dyn QueryFragment<Vsql>>,
    offset: Option<&dyn QueryFragment<Vsql>>,
    mut out: AstPass<'_, '_, Vsql>,
) -> QueryResult<()> {
    if let Some(offset) = offset {
        out.push_sql(&format!(" OFFSET {} ROWS", rows(offset)?));
    }
    if let Some(limit) = limit {
        out.push_sql(&format!(" FETCH FIRST {} ROWS ONLY", rows(limit)?));
    }

    Ok(())
}

impl QueryFragment<Vsql> for LimitOffsetClause<NoLimitClause, NoOffsetClause> {
    fn walk_ast<'b>(&'b self, out: AstPass<'_, 'b, Vsql>) -> QueryResult<()> {
        walk_limit_offset(None, None, out)
    }
}

impl<L> QueryFragment<Vsql> for LimitOffsetClause<LimitClause<L>, NoOffsetClause>
where
    L: QueryFragment<Vsql>,
{
    fn walk_ast<'b>(&'b self, out: AstPass<'_, 'b, Vsql>) -> QueryResult<()> {
        walk_limit_offset(Some(&self.limit_clause), None, out)
    }
}

impl<O> QueryFragment<Vsql> for LimitOffsetClause<NoLimitClause, OffsetClause<O>>
where
    O: QueryFragment<Vsql>,
{
    fn walk_ast<'b>(&'b self, out: AstPass<'_, 'b, Vsql>) -> QueryResult<()> {
        walk_limit_offset(None, Some(&self.offset_clause), out)
    }
}

impl<L, O> QueryFragment<Vsql> for LimitOffsetClause<LimitClause<L>, OffsetClause<O>>
where
    L: QueryFragment<Vsql>,
    O: QueryFragment<Vsql>,
{
    fn walk_ast<'b>(&'b self, out: AstPass<'_, 'b, Vsql>) -> QueryResult<()> {
        walk_limit_offset(Some(&self.limit_clause), Some(&self.offset_clause), out)
    }
}

impl QueryFragment<Vsql> for BoxedLimitOffsetClause<'_, Vsql> {
    fn walk_ast<'b>(&'b self, out: AstPass<'_, 'b, Vsql>) -> QueryResult<()> {
        walk_limit_offset(
            self.limit.as_deref().map(|l| l as _),
            self.offset.as_deref().map(|o| o as _),
            out,
        )
    }
}

impl QueryFragment<Vsql> for BoxedCloneLimitOffsetClause<'_, Vsql> {
    fn walk_ast<'b>(&'b self, out: AstPass<'_, 'b, Vsql>) -> QueryResult<()> {
        walk_limit_offset(
            self.limit.as_deref().map(|l| l as _),
            self.offset.as_deref().map(|o| o as _),
            out,
        )
    }
}

impl<'a> IntoBoxedClause<'a, Vsql> for LimitOffsetClause<NoLimitClause, NoOffsetClause> {
    type BoxedClause = BoxedLimitOffsetClause<'a, Vsql>;

    fn into_boxed(self) -> Self::BoxedClause {
        BoxedLimitOffsetClause {
            limit: None,
            offset: None,
        }
    }
}

impl<'a, L> IntoBoxedClause<'a, Vsql> for LimitOffsetClause<LimitClause<L>, NoOffsetClause>
where
    L: QueryFragment<Vsql> + Send + 'a,
{
    type BoxedClause = BoxedLimitOffsetClause<'a, Vsql>;

    fn into_boxed(self) -> Self::BoxedClause {
        BoxedLimitOffsetClause {
            limit: Some(Box::new(self.limit_clause)),
            offset: None,
        }
    }
}

impl<'a, O> IntoBoxedClause<'a, Vsql> for LimitOffsetClause<NoLimitClause, OffsetClause<O>>
where
    O: QueryFragment<Vsql> + Send + 'a,
{
    type BoxedClause = BoxedLimitOffsetClause<'a, Vsql>;

    fn into_boxed(self) -> Self::BoxedClause {
        BoxedLimitOffsetClause {
            limit: None,
            offset: Some(Box::new(self.offset_clause)),
        }
    }
}

impl<'a, L, O> IntoBoxedClause<'a, Vsql> for LimitOffsetClause<LimitClause<L>, OffsetClause<O>>
where
    L: QueryFragment<Vsql> + Send + 'a,
    O: QueryFragment<Vsql> + Send + 'a,
{
    type BoxedClause = BoxedLimitOffsetClause<'a, Vsql>;

    fn into_boxed(self) -> Self::BoxedClause {
        BoxedLimitOffsetClause {
            limit: Some(Box::new(self.limit_clause)),
            offset: Some(Box::new(self.offset_clause)),
        }
    }
}

impl<'a> IntoBoxedCloneClause<'a, Vsql> for LimitOffsetClause<NoLimitClause, NoOffsetClause> {
    type BoxedCloneClause = BoxedCloneLimitOffsetClause<'a, Vsql>;

    fn into_boxed_clone(self) -> Self::BoxedCloneClause {
        BoxedCloneLimitOffsetClause {
            limit: None,
            offset: None,
        }
    }
}

impl<'a, L> IntoBoxedCloneClause<'a, Vsql> for LimitOffsetClause<LimitClause<L>, NoOffsetClause>
where
    L: QueryFragment<Vsql> + Send + Sync + 'a,
{
    type BoxedCloneClause = BoxedCloneLimitOffsetClause<'a, Vsql>;

    fn into_boxed_clone(self) -> Self::BoxedCloneClause {
        BoxedCloneLimitOffsetClause {
            limit: Some(Arc::new(self.limit_clause)),
            offset: None,
        }
    }
}

impl<'a, O> IntoBoxedCloneClause<'a, Vsql> for LimitOffsetClause<NoLimitClause, OffsetClause<O>>
where
    O: QueryFragment<Vsql> + Send + Sync + 'a,
{
    type BoxedCloneClause = BoxedCloneLimitOffsetClause<'a, Vsql>;

    fn into_boxed_clone(self) -> Self::BoxedCloneClause {
        BoxedCloneLimitOffsetClause {
            limit: None,
            offset: Some(Arc::new(self.offset_clause)),
        }
    }
}

impl<'a, L, O> IntoBoxedCloneClause<'a, Vsql> for LimitOffsetClause<LimitClause<L>, OffsetClause<O>>
where
    L: QueryFragment<Vsql> + Send + Sync + 'a,
    O: QueryFragment<Vsql> + Send + Sync + 'a,
{
    type BoxedCloneClause = BoxedCloneLimitOffsetClause<'a, Vsql>;

    fn into_boxed_clone(self) -> Self::BoxedCloneClause {
        BoxedCloneLimitOffsetClause {
            limit: Some(Arc::new(self.limit_clause)),
            offset: Some(Arc::new(self.offset_clause)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use diesel::sql_types::BigInt;

    #[test]
    fn rows_must_be_a_bound_integer() {
        assert_eq!(
            rows(&diesel::dsl::sql::<BigInt>("1"))
                .unwrap_err()
                .to_string(),
            "the number of rows of a limit or offset must be an integer"
        );
    }
}
