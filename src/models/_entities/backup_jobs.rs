//! `SeaORM` Entity, written to match migration m20261203_000003_backups.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "backup_jobs")]
pub struct Model {
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    #[sea_orm(primary_key)]
    pub id: i64,
    pub app_id: Option<i64>,
    pub hour: i32,
    pub minute: i32,
    pub keep: i32,
    pub enabled: bool,
    pub last_run_at: Option<DateTimeWithTimeZone>,
    /// Days between restore drills; 0 is off (m20261214_000003).
    pub drill_days: i32,
    /// When the last drill started.
    pub drilled_at: Option<DateTimeWithTimeZone>,
    /// `running`, `passed`, `failed`, or `skipped` (no room on the server).
    pub drill_status: Option<String>,
    /// What it found, or why it failed.
    #[sea_orm(column_type = "Text", nullable)]
    pub drill_note: Option<String>,
    /// Drills skipped in a row for want of room (m20261214_000003_*_skips).
    pub drill_skips: i32,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
