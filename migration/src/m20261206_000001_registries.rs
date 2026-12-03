use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // One login per registry host; the password is sealed with the panel key.
        create_table(
            m,
            "registries",
            &[
                ("id", ColType::PkAuto),
                ("host", ColType::StringUniq),
                ("username", ColType::String),
                ("password_sealed", ColType::Blob),
            ],
            &[],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "registries").await
    }
}
