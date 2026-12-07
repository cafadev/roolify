use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// More routes of a public component (one `host` or `host/path` per line),
/// and a server's base domain: its public components answer on
/// `<slug>.<base>`.
const COLUMNS: [(&str, &str); 2] = [("apps", "domains"), ("servers", "base_domain")];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for (table, column) in COLUMNS {
            m.get_connection()
                .execute_unprepared(&format!(
                    "ALTER TABLE {table} ADD COLUMN {column} TEXT NULL"
                ))
                .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for (table, column) in COLUMNS {
            m.get_connection()
                .execute_unprepared(&format!("ALTER TABLE {table} DROP COLUMN {column}"))
                .await?;
        }
        Ok(())
    }
}
