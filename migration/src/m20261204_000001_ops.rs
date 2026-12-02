use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // One row per series every 15 s, kept 24 h. `at` is unix seconds and
        // there are no timestamps columns: this table is written most often.
        // app_id NULL is the host.
        let db = m.get_connection();
        db.execute_unprepared(
            "CREATE TABLE metrics (
                id INTEGER PRIMARY KEY,
                at BIGINT NOT NULL,
                app_id BIGINT NULL,
                cpu DOUBLE NOT NULL,
                mem BIGINT NOT NULL,
                mem_pct DOUBLE NOT NULL,
                disk_pct DOUBLE NULL
            )",
        )
        .await?;
        db.execute_unprepared("CREATE INDEX metrics_app_at ON metrics (app_id, at)")
            .await?;
        db.execute_unprepared("CREATE INDEX metrics_at ON metrics (at)")
            .await?;
        create_table(
            m,
            "alert_rules",
            &[
                ("id", ColType::PkAuto),
                ("metric", ColType::StringUniq),
                ("threshold", ColType::Double),
                ("enabled", ColType::Boolean),
            ],
            &[],
        )
        .await?;
        db.execute_unprepared(
            "INSERT INTO alert_rules (created_at, updated_at, metric, threshold, enabled) VALUES
             (CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, 'cpu', 90, true),
             (CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, 'mem', 90, true),
             (CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, 'disk', 85, true)",
        )
        .await?;
        // created_at is when the alert opened. open_sent and resolve_sent
        // make the table an outbox: a crash between the change and the send
        // sends it on the next tick instead of losing it.
        create_table(
            m,
            "alerts",
            &[
                ("id", ColType::PkAuto),
                ("app_id", ColType::BigIntegerNull),
                ("metric", ColType::String),
                ("value", ColType::Double),
                ("threshold", ColType::Double),
                ("resolved_at", ColType::TimestampWithTimeZoneNull),
                // NULL when the series stopped reporting.
                ("resolved_value", ColType::DoubleNull),
                ("open_sent", ColType::Boolean),
                ("resolve_sent", ColType::Boolean),
            ],
            &[],
        )
        .await?;
        create_table(
            m,
            "notify_channels",
            &[
                ("id", ColType::PkAuto),
                ("kind", ColType::String),
                ("name", ColType::String),
                ("config_sealed", ColType::Blob),
                ("deploy_success", ColType::Boolean),
                ("last_error", ColType::TextNull),
                ("last_sent_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "notify_channels").await?;
        drop_table(m, "alerts").await?;
        drop_table(m, "alert_rules").await?;
        drop_table(m, "metrics").await
    }
}
