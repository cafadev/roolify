use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        create_table(
            m,
            "deployments",
            &[
                ("id", ColType::PkAuto),
                ("status", ColType::String),
                ("step", ColType::StringNull),
                ("image", ColType::String),
                ("container_name", ColType::StringNull),
                ("error", ColType::TextNull),
                ("finished_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[("app", "")],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "deployments").await
    }
}
