use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // What an alert that is not about an App's metric is about: the
        // server of an `unreachable` alert, the backup job of a `backup` one.
        m.get_connection()
            .execute_unprepared("ALTER TABLE alerts ADD COLUMN subject_id BIGINT")
            .await?;
        // When a user stopped a component on purpose: no "container
        // stopped" alert until Start or a deploy clears it.
        m.get_connection()
            .execute_unprepared(
                "ALTER TABLE apps ADD COLUMN stopped_at timestamp_with_timezone_text NULL",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared("ALTER TABLE apps DROP COLUMN stopped_at")
            .await?;
        m.get_connection()
            .execute_unprepared("ALTER TABLE alerts DROP COLUMN subject_id")
            .await?;
        Ok(())
    }
}
