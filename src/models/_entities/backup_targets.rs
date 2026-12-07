//! `SeaORM` Entity, written to match migration m20261203_000003_backups.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "backup_targets")]
pub struct Model {
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    #[sea_orm(primary_key)]
    pub id: i64,
    pub endpoint: String,
    pub region: String,
    pub bucket: String,
    pub access_key: String,
    #[sea_orm(column_type = "Blob")]
    #[serde(skip)]
    pub secret_sealed: Vec<u8>,
    /// `s3`, `sftp` or `webdav` (m20261213_000006).
    pub kind: String,
    pub public_key: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}

impl ActiveModelBehavior for ActiveModel {}
