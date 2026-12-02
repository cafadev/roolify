use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // One S3-compatible bucket for every backup.
        create_table(
            m,
            "backup_targets",
            &[
                ("id", ColType::PkAuto),
                ("endpoint", ColType::String),
                ("region", ColType::String),
                ("bucket", ColType::String),
                ("access_key", ColType::String),
                ("secret_sealed", ColType::Blob),
            ],
            &[],
        )
        .await?;
        // A schedule: an app's data, or the panel's own database when
        // app_id is NULL.
        create_table(
            m,
            "backup_jobs",
            &[
                ("id", ColType::PkAuto),
                ("app_id", ColType::BigIntegerNull),
                ("hour", ColType::Integer),
                ("minute", ColType::Integer),
                ("keep", ColType::Integer),
                ("enabled", ColType::Boolean),
                ("last_run_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await?;
        create_table(
            m,
            "backups",
            &[
                ("id", ColType::PkAuto),
                ("job_id", ColType::BigInteger),
                ("prefix", ColType::String),
                ("size", ColType::BigIntegerNull),
                ("status", ColType::String),
                ("error", ColType::TextNull),
                ("finished_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "backups").await?;
        drop_table(m, "backup_jobs").await?;
        drop_table(m, "backup_targets").await
    }
}
