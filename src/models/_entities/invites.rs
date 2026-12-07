//! `SeaORM` Entity, written to match migration m20261210_000003_members_roles.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "invites")]
pub struct Model {
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    #[sea_orm(primary_key)]
    pub id: i64,
    pub email: String,
    pub role: String,
    /// JSON array of project ids; `None` reaches every project.
    #[sea_orm(column_type = "Text", nullable)]
    pub projects: Option<String>,
    #[sea_orm(unique)]
    #[serde(skip)]
    pub token_hash: String,
    pub expires_at: DateTimeWithTimeZone,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
