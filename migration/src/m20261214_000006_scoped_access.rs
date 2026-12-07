use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// The projects a member, a token or an invite reaches: a JSON array of
/// project ids, or NULL for every project (what existing rows keep).
const TABLES: [&str; 3] = ["users", "api_tokens", "invites"];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for t in TABLES {
            db.execute_unprepared(&format!("ALTER TABLE {t} ADD COLUMN projects TEXT NULL"))
                .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for t in TABLES {
            db.execute_unprepared(&format!("ALTER TABLE {t} DROP COLUMN projects"))
                .await?;
        }
        Ok(())
    }
}
