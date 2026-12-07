use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // A dump loaded into a database component. `source` names where it
        // came from without secrets: a URL's host and path, never its query.
        // `log` holds the steps the panel shows while it runs.
        create_table(
            m,
            "dump_imports",
            &[
                ("id", ColType::PkAuto),
                ("app_id", ColType::BigInteger),
                ("source", ColType::String),
                ("status", ColType::String),
                ("log", ColType::Text),
                ("error", ColType::TextNull),
                ("finished_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "dump_imports").await
    }
}
