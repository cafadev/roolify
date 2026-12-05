use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Where App logs are forwarded. The settings (URLs, tokens) are
        // sealed: every one of them may be a secret.
        create_table(
            m,
            "log_drains",
            &[
                ("id", ColType::PkAuto),
                ("kind", ColType::String),
                ("name", ColType::String),
                ("config_sealed", ColType::Blob),
                ("last_error", ColType::TextNull),
                ("last_sent_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "log_drains").await
    }
}
