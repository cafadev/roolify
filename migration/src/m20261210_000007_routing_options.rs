use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Routing options of a public component: a www/apex redirect, basic auth
/// (bcrypt hash) and an uploaded certificate (key sealed, expiry in Unix
/// seconds).
const COLUMNS: [(&str, &str); 6] = [
    ("domain_redirect", "TEXT NULL"),
    ("basic_auth_user", "TEXT NULL"),
    ("basic_auth_hash", "TEXT NULL"),
    ("tls_cert", "TEXT NULL"),
    ("tls_key", "BLOB NULL"),
    ("tls_not_after", "BIGINT NULL"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for (name, ty) in COLUMNS {
            m.get_connection()
                .execute_unprepared(&format!("ALTER TABLE apps ADD COLUMN {name} {ty}"))
                .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for (name, _) in COLUMNS {
            m.get_connection()
                .execute_unprepared(&format!("ALTER TABLE apps DROP COLUMN {name}"))
                .await?;
        }
        Ok(())
    }
}
