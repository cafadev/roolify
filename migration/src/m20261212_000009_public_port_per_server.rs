use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// The panel host is a server like any other here: `server_id IS NULL`.
const PER_SERVER: &str = "CREATE TRIGGER apps_public_port_per_server
BEFORE UPDATE OF public_port ON apps
WHEN NEW.public_port IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'public port taken on this server')
    WHERE EXISTS (
        SELECT 1 FROM apps a LEFT JOIN app_groups g ON g.id = a.group_id
        WHERE a.public_port = NEW.public_port AND a.id <> NEW.id
          AND g.server_id IS (SELECT server_id FROM app_groups WHERE id = NEW.group_id)
    );
END";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // One database per host port on each server, even when two Admins
        // open it at once; two servers may use the same port.
        let db = m.get_connection();
        db.execute_unprepared("DROP INDEX IF EXISTS apps_public_port")
            .await?;
        db.execute_unprepared(PER_SERVER).await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        db.execute_unprepared("DROP TRIGGER IF EXISTS apps_public_port_per_server")
            .await?;
        db.execute_unprepared(
            "CREATE UNIQUE INDEX apps_public_port ON apps(public_port) WHERE public_port IS NOT NULL",
        )
        .await?;
        Ok(())
    }
}
