use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // The host port a database is published on; NULL keeps it private.
        m.get_connection()
            .execute_unprepared("ALTER TABLE apps ADD COLUMN public_port INTEGER NULL")
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared("ALTER TABLE apps DROP COLUMN public_port")
            .await?;
        Ok(())
    }
}
