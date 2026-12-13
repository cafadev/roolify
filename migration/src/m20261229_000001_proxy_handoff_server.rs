use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// A handoff per server (`server_id IS NULL`: the panel host): the unique
/// container name gives way to one row per server. SQLite cannot drop a
/// column constraint, so the table is rebuilt; it holds at most one row.
const UP: &[&str] = &[
    "ALTER TABLE proxy_handoffs RENAME TO proxy_handoffs_old",
    "CREATE TABLE proxy_handoffs (
        created_at timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
        updated_at timestamp_with_timezone_text NOT NULL DEFAULT CURRENT_TIMESTAMP,
        id integer NOT NULL PRIMARY KEY AUTOINCREMENT,
        server_id bigint NULL REFERENCES servers(id) ON DELETE RESTRICT,
        fallback varchar NOT NULL,
        network varchar NOT NULL,
        record text NOT NULL
    )",
    "CREATE UNIQUE INDEX proxy_handoffs_server ON proxy_handoffs(IFNULL(server_id, 0))",
    "INSERT INTO proxy_handoffs (created_at, updated_at, fallback, network, record)
        SELECT created_at, updated_at, fallback, network, record FROM proxy_handoffs_old",
    "DROP TABLE proxy_handoffs_old",
    // The server whose Caddy forwards the domain; a domain stays unique.
    "ALTER TABLE fallback_domains ADD COLUMN server_id bigint NULL REFERENCES servers(id) ON DELETE CASCADE",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for s in UP {
            db.execute_unprepared(s).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for s in [
            "DELETE FROM fallback_domains WHERE server_id IS NOT NULL",
            "ALTER TABLE fallback_domains DROP COLUMN server_id",
            "DELETE FROM proxy_handoffs WHERE server_id IS NOT NULL",
            "DROP INDEX proxy_handoffs_server",
            "ALTER TABLE proxy_handoffs DROP COLUMN server_id",
        ] {
            db.execute_unprepared(s).await?;
        }
        Ok(())
    }
}
