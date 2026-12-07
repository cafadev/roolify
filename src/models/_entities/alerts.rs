//! `SeaORM` Entity, written to match migration m20261204_000001_ops.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "alerts")]
pub struct Model {
    /// When the alert opened.
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    #[sea_orm(primary_key)]
    pub id: i64,
    /// `None` is the host.
    pub app_id: Option<i64>,
    pub metric: String,
    pub value: f64,
    pub threshold: f64,
    pub resolved_at: Option<DateTimeWithTimeZone>,
    /// `None` when the alert closed because its series stopped reporting.
    pub resolved_value: Option<f64>,
    /// The server of an `unreachable` alert, the backup job of a `backup`
    /// one; `None` otherwise.
    pub subject_id: Option<i64>,
    pub open_sent: bool,
    pub resolve_sent: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
