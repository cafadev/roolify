use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Config files a component mounts: written by the panel at deploy,
        // edited in Settings.
        create_table(
            m,
            "component_files",
            &[
                ("id", ColType::PkAuto),
                ("path", ColType::String),
                ("content", ColType::Text),
            ],
            &[("app", "")],
        )
        .await?;
        m.create_index(
            Index::create()
                .name("idx_component_files_app_path")
                .table(Alias::new("component_files"))
                .col(Alias::new("app_id"))
                .col(Alias::new("path"))
                .unique()
                .to_owned(),
        )
        .await?;
        // Compose-syntax settings: entrypoint, healthcheck, start order,
        // ports and container options.
        m.get_connection()
            .execute_unprepared("ALTER TABLE apps ADD COLUMN advanced TEXT NULL")
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared("ALTER TABLE apps DROP COLUMN advanced")
            .await?;
        drop_table(m, "component_files").await
    }
}
