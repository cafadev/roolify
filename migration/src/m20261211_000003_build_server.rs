use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// A Git component may build on another server and push its image to a
/// registry. A server something builds on cannot be deleted.
const UP: [&str; 2] = [
    "ALTER TABLE apps ADD COLUMN build_server_id BIGINT NULL \
     REFERENCES servers (id) ON DELETE RESTRICT",
    "ALTER TABLE apps ADD COLUMN build_image TEXT NULL",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for sql in UP {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for col in ["build_server_id", "build_image"] {
            db.execute_unprepared(&format!("ALTER TABLE apps DROP COLUMN {col}"))
                .await?;
        }
        Ok(())
    }
}
