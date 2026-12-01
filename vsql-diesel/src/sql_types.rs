//! SQL types of vsql that diesel doesn't have.

/// A `TIMESTAMP WITH TIME ZONE`, which is a [`vsql::Timestamp`] (with an
/// offset), a `chrono::DateTime<Utc>` or `chrono::DateTime<FixedOffset>`
/// with the `chrono` feature, or a `time::OffsetDateTime` with the `time`
/// feature.
///
/// ```
/// diesel::table! {
///     use diesel::sql_types::*;
///     use vsql_diesel::sql_types::Timestamptz;
///
///     events (id) {
///         id -> Integer,
///         happened -> Timestamptz,
///     }
/// }
/// ```
#[derive(
    Debug, Clone, Copy, Default, diesel::query_builder::QueryId, diesel::sql_types::SqlType,
)]
pub struct Timestamptz;

/// `TIMESTAMP WITH TIME ZONE + INTERVAL`, which diesel's `table!` needs.
impl diesel::sql_types::ops::Add for Timestamptz {
    type Rhs = diesel::sql_types::Interval;
    type Output = Timestamptz;
}

/// `TIMESTAMP WITH TIME ZONE - INTERVAL`, which diesel's `table!` needs.
impl diesel::sql_types::ops::Sub for Timestamptz {
    type Rhs = diesel::sql_types::Interval;
    type Output = Timestamptz;
}
