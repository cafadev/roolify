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
        // One database per host port, even when two Admins open it at once.
        m.get_connection()
            .execute_unprepared(
                "CREATE UNIQUE INDEX apps_public_port ON apps(public_port) WHERE public_port IS NOT NULL",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // A later migration may have kept its per-server trigger on this
        // column (see m20261212_000009); SQLite keeps a column a trigger
        // reads, and the ports go with the column anyway.
        m.get_connection()
            .execute_unprepared("DROP TRIGGER IF EXISTS apps_public_port_per_server")
            .await?;
        m.get_connection()
            .execute_unprepared("DROP INDEX IF EXISTS apps_public_port")
            .await?;
        m.get_connection()
            .execute_unprepared("ALTER TABLE apps DROP COLUMN public_port")
            .await?;
        Ok(())
    }
}
