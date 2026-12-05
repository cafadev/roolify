use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const COLUMNS: [&str; 3] = ["watch_paths", "cpu_limit", "mem_limit"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Watch paths: globs, one per line. Limits: as typed, "0.5", "512m".
        for c in COLUMNS {
            m.get_connection()
                .execute_unprepared(&format!("ALTER TABLE apps ADD COLUMN {c} TEXT NULL"))
                .await?;
        }
        // Panel-wide secrets by name, sealed with the panel key.
        create_table(
            m,
            "panel_secrets",
            &[
                ("id", ColType::PkAuto),
                ("name", ColType::StringUniq),
                ("value_sealed", ColType::Blob),
            ],
            &[],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "panel_secrets").await?;
        for c in COLUMNS {
            m.get_connection()
                .execute_unprepared(&format!("ALTER TABLE apps DROP COLUMN {c}"))
                .await?;
        }
        Ok(())
    }
}
