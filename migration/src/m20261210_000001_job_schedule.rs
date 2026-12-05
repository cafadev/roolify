use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // A job's cron expression, read in UTC. Empty: it runs only during
        // a deploy.
        m.get_connection()
            .execute_unprepared("ALTER TABLE apps ADD COLUMN schedule TEXT NULL")
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared("ALTER TABLE apps DROP COLUMN schedule")
            .await?;
        Ok(())
    }
}
