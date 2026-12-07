use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: [&str; 4] = [
    // Every job drills a restore every 30 days unless turned off (0).
    "ALTER TABLE backup_jobs ADD COLUMN drill_days INTEGER NOT NULL DEFAULT 30",
    // The last drill: when it started, how it went (running, passed,
    // failed, or skipped for want of room), and what it found or why.
    "ALTER TABLE backup_jobs ADD COLUMN drilled_at timestamp_with_timezone_text NULL",
    "ALTER TABLE backup_jobs ADD COLUMN drill_status TEXT NULL",
    "ALTER TABLE backup_jobs ADD COLUMN drill_note TEXT NULL",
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
            "ALTER TABLE backup_jobs DROP COLUMN drill_note",
            "ALTER TABLE backup_jobs DROP COLUMN drill_status",
            "ALTER TABLE backup_jobs DROP COLUMN drilled_at",
            "ALTER TABLE backup_jobs DROP COLUMN drill_days",
        ] {
            m.get_connection().execute_unprepared(sql).await?;
        }
        Ok(())
    }
}
