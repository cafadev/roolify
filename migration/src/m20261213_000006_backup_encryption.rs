use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: [&str; 3] = [
    // Where backups go: s3, sftp or webdav. Saved targets are S3 buckets.
    "ALTER TABLE backup_targets ADD COLUMN kind TEXT NOT NULL DEFAULT 's3'",
    // The public half of the key the panel made for an SFTP target.
    "ALTER TABLE backup_targets ADD COLUMN public_key TEXT NULL",
    // Backups made before this one were uploaded as they are.
    "ALTER TABLE backups ADD COLUMN encrypted BOOLEAN NOT NULL DEFAULT 0",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for sql in UP {
            m.get_connection().execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for sql in [
            "ALTER TABLE backups DROP COLUMN encrypted",
            "ALTER TABLE backup_targets DROP COLUMN public_key",
            "ALTER TABLE backup_targets DROP COLUMN kind",
        ] {
            m.get_connection().execute_unprepared(sql).await?;
        }
        Ok(())
    }
}
