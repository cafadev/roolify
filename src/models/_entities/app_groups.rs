//! `SeaORM` Entity, written to match migration m20261207_000001_app_groups.
//! The UI calls this an App: components sharing a network and env vars.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "app_groups")]
pub struct Model {
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    #[sea_orm(primary_key)]
    pub id: i64,
    pub project_id: i64,
    pub name: String,
    #[sea_orm(unique)]
    pub slug: String,
    /// Pull requests open a preview of this App.
    pub previews: bool,
    /// Set on a preview: the App it copies.
    pub preview_of: Option<i64>,
    /// Set on a preview: its pull request's number.
    pub preview_number: Option<i64>,
    /// Set on a preview whose pull request closed during its deploy: the
    /// deploy removes it when it ends.
    pub preview_closing: bool,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
