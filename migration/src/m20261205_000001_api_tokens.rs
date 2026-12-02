use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Only the SHA-256 of a token is stored; the token is shown once.
        create_table(
            m,
            "api_tokens",
            &[
                ("id", ColType::PkAuto),
                ("name", ColType::String),
                ("token_hash", ColType::StringUniq),
                ("last_used_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "api_tokens").await
    }
}
