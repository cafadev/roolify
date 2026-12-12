use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // A database component whose data comes from another platform's
        // container on the same server: `source_container` is copied into
        // component `app_id` once it deploys. `status` is pending, running,
        // done or failed; `problem` says why it failed.
        create_table(
            m,
            "migration_copies",
            &[
                ("id", ColType::PkAuto),
                ("app_id", ColType::BigIntegerUniq),
                ("source_container", ColType::String),
                ("status", ColType::String),
                ("problem", ColType::StringNull),
            ],
            &[],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "migration_copies").await
    }
}
