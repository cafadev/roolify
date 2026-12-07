use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Drills skipped in a row for want of room on the server; three
        // open a warning, a drill that runs clears it.
        m.get_connection()
            .execute_unprepared(
                "ALTER TABLE backup_jobs ADD COLUMN drill_skips INTEGER NOT NULL DEFAULT 0",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared("ALTER TABLE backup_jobs DROP COLUMN drill_skips")
            .await?;
        Ok(())
    }
}
