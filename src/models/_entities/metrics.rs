//! `SeaORM` Entity, written to match migration m20261204_000001_ops.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "metrics")]
pub struct Model {
    #[sea_orm(primary_key)]
    pub id: i64,
    /// Unix seconds.
    pub at: i64,
    /// `None` is the host.
    pub app_id: Option<i64>,
    /// Percent of the whole host (all CPUs = 100).
    pub cpu: f64,
    pub mem: i64,
    pub mem_pct: f64,
    /// Host only.
    pub disk_pct: Option<f64>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
