use sea_orm_migration::prelude::*;
use sea_orm_migration::sea_orm::Statement;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// The panel host is a server like any other here: `server_id IS NULL`.
const PER_SERVER: &str = "CREATE TRIGGER apps_public_port_per_server
BEFORE UPDATE OF public_port, server_id ON apps
WHEN NEW.public_port IS NOT NULL
BEGIN
    SELECT RAISE(ABORT, 'public port taken on this server')
    WHERE EXISTS (
        SELECT 1 FROM apps a
        WHERE a.public_port = NEW.public_port AND a.id <> NEW.id
          AND a.server_id IS NEW.server_id
    );
END";

/// The rule as m20261212_000009 wrote it, for the way back.
const PER_APP_SERVER: &str = "CREATE TRIGGER apps_public_port_per_server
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

/// Apps with components on more than one server.
const SPLIT: &str = "SELECT COUNT(*) AS n FROM (SELECT group_id FROM apps
    GROUP BY group_id HAVING COUNT(DISTINCT coalesce(server_id, 0)) > 1)";

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    /// One connection for every step. Over a pool, the one that creates the
    /// trigger can still hold the schema from before another dropped it.
    fn use_transaction(&self) -> Option<bool> {
        Some(true)
    }

    /// Each component runs on a server of its own choosing; an App only
    /// groups them. Every component starts on the server its App had.
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for sql in [
            // A server in use cannot be deleted. NULL is the panel host.
            "ALTER TABLE apps ADD COLUMN server_id BIGINT NULL \
             REFERENCES servers (id) ON DELETE RESTRICT",
            "UPDATE apps SET server_id = \
             (SELECT g.server_id FROM app_groups g WHERE g.id = apps.group_id)",
            "DROP TRIGGER IF EXISTS apps_public_port_per_server",
            PER_SERVER,
            "ALTER TABLE app_groups DROP COLUMN server_id",
            // An adopted container is on its component's server.
            "DROP INDEX IF EXISTS apps_adopted_once",
            "ALTER TABLE apps DROP COLUMN adopted_server_id",
            "CREATE UNIQUE INDEX apps_adopted_once ON apps \
             (coalesce(server_id, 0), adopted_container) \
             WHERE adopted_container IS NOT NULL",
        ] {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        // One server per App cannot say where these run: change nothing.
        let split = db
            .query_one_raw(Statement::from_string(db.get_database_backend(), SPLIT))
            .await?
            .and_then(|r| r.try_get::<i64>("", "n").ok())
            .unwrap_or(0);
        if split > 0 {
            return Err(DbErr::Custom(format!(
                "{split} App(s) have services on more than one server: \
                 bring each App to one server before going back"
            )));
        }
        for sql in [
            "ALTER TABLE app_groups ADD COLUMN server_id BIGINT NULL \
             REFERENCES servers (id) ON DELETE RESTRICT",
            "UPDATE app_groups SET server_id = \
             (SELECT max(a.server_id) FROM apps a WHERE a.group_id = app_groups.id)",
            "DROP TRIGGER IF EXISTS apps_public_port_per_server",
            PER_APP_SERVER,
            "DROP INDEX IF EXISTS apps_adopted_once",
            "ALTER TABLE apps ADD COLUMN adopted_server_id BIGINT NULL",
            "UPDATE apps SET adopted_server_id = server_id WHERE adopted_container IS NOT NULL",
            "CREATE UNIQUE INDEX apps_adopted_once ON apps \
             (coalesce(adopted_server_id, 0), adopted_container) \
             WHERE adopted_container IS NOT NULL",
            "ALTER TABLE apps DROP COLUMN server_id",
        ] {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }
}
