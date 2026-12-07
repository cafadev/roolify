//! `SeaORM` Entity, written to match migrations m20261205_000001_api_tokens,
//! m20261210_000003_members_roles and m20261210_000008_api_token_role.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "api_tokens")]
pub struct Model {
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    #[sea_orm(primary_key)]
    pub id: i64,
    pub name: String,
    #[sea_orm(unique)]
    #[serde(skip)]
    pub token_hash: String,
    pub last_used_at: Option<DateTimeWithTimeZone>,
    pub user_id: Option<i64>,
    pub role: String,
    /// JSON array of project ids; `None` reaches every project.
    #[sea_orm(column_type = "Text", nullable)]
    pub projects: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
