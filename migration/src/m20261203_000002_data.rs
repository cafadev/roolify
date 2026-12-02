use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        create_table(
            m,
            "app_volumes",
            &[
                ("id", ColType::PkAuto),
                ("name", ColType::String),
                ("mount_path", ColType::String),
            ],
            &[("app", "")],
        )
        .await?;
        m.create_index(
            Index::create()
                .name("idx_app_volumes_app_name")
                .table(Alias::new("app_volumes"))
                .col(Alias::new("app_id"))
                .col(Alias::new("name"))
                .unique()
                .to_owned(),
        )
        .await?;
        let db = m.get_connection();
        for sql in [
            // app, postgres, mysql, redis, mongodb or compose.
            "ALTER TABLE apps ADD COLUMN kind TEXT NOT NULL DEFAULT 'app'",
            "ALTER TABLE apps ADD COLUMN compose TEXT NULL",
            "ALTER TABLE apps ADD COLUMN compose_service TEXT NULL",
        ] {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for col in ["kind", "compose", "compose_service"] {
            db.execute_unprepared(&format!("ALTER TABLE apps DROP COLUMN {col}"))
                .await?;
        }
        drop_table(m, "app_volumes").await
    }
}
