use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        create_table(
            m,
            "projects",
            &[
                ("id", ColType::PkAuto),
                ("name", ColType::String),
                ("slug", ColType::StringUniq),
                ("description", ColType::TextNull),
            ],
            &[],
        )
        .await?;
        let db = m.get_connection();
        // Every app belongs to a project; existing apps move into this one.
        db.execute_unprepared(
            "INSERT INTO projects (id, name, slug, created_at, updated_at) \
             VALUES (1, 'Default', 'default', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
        )
        .await?;
        // SQLite cannot add a NOT NULL column with a REFERENCES clause; the
        // panel keeps the link valid (a project with apps cannot be deleted).
        db.execute_unprepared("ALTER TABLE apps ADD COLUMN project_id INTEGER NOT NULL DEFAULT 1")
            .await?;
        db.execute_unprepared("CREATE INDEX idx_apps_project ON apps (project_id)")
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        db.execute_unprepared("DROP INDEX idx_apps_project").await?;
        db.execute_unprepared("ALTER TABLE apps DROP COLUMN project_id")
            .await?;
        drop_table(m, "projects").await
    }
}
