use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// An App may open a preview per pull request; a preview is an App of
/// its own that points back at the App it copies.
const UP: [&str; 5] = [
    "ALTER TABLE app_groups ADD COLUMN previews BOOLEAN NOT NULL DEFAULT FALSE",
    "ALTER TABLE app_groups ADD COLUMN preview_of BIGINT NULL",
    "ALTER TABLE app_groups ADD COLUMN preview_number BIGINT NULL",
    "ALTER TABLE app_groups ADD COLUMN preview_closing BOOLEAN NOT NULL DEFAULT FALSE",
    "CREATE UNIQUE INDEX idx_app_groups_preview ON app_groups (preview_of, preview_number)",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for sql in UP {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        db.execute_unprepared("DROP INDEX idx_app_groups_preview")
            .await?;
        for col in [
            "previews",
            "preview_of",
            "preview_number",
            "preview_closing",
        ] {
            db.execute_unprepared(&format!("ALTER TABLE app_groups DROP COLUMN {col}"))
                .await?;
        }
        Ok(())
    }
}
