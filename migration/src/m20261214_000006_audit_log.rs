use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Who changed what, from where. Names, not ids, so a row outlives the
        // member, token or component it names. `created_at` is when.
        create_table(
            m,
            "audit_events",
            &[
                ("id", ColType::PkAuto),
                ("actor", ColType::String),
                ("action", ColType::String),
                ("target", ColType::String),
                ("ip", ColType::StringNull),
            ],
            &[],
        )
        .await?;
        let db = m.get_connection();
        db.execute_unprepared(
            "CREATE INDEX idx_audit_events_created_at ON audit_events (created_at)",
        )
        .await?;
        // Append-only: no row changes, and a row goes only once it is past
        // the 90 days the log keeps.
        db.execute_unprepared(
            "CREATE TRIGGER audit_events_no_update BEFORE UPDATE ON audit_events \
             BEGIN SELECT RAISE(ABORT, 'the audit log is append-only'); END",
        )
        .await?;
        db.execute_unprepared(
            "CREATE TRIGGER audit_events_keep_90_days BEFORE DELETE ON audit_events \
             WHEN OLD.created_at >= datetime('now', '-90 days') \
             BEGIN SELECT RAISE(ABORT, 'the audit log keeps 90 days'); END",
        )
        .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "audit_events").await
    }
}
