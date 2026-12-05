use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Machines the panel deploys to over SSH. The panel host is not a
        // row: an App with no server runs there.
        create_table(
            m,
            "servers",
            &[
                ("id", ColType::PkAuto),
                ("name", ColType::StringUniq),
                ("host", ColType::String),
                ("port", ColType::Integer),
                ("user", ColType::String),
                // The panel's ed25519 private key for it, sealed.
                ("ssh_key", ColType::Blob),
                ("ssh_key_pub", ColType::String),
                // unknown, ok or error, from the last check.
                ("status", ColType::String),
                ("last_error", ColType::TextNull),
                ("checked_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await?;
        // The App (all its components) runs on this server; NULL is the
        // panel host. A server in use cannot be deleted.
        m.get_connection()
            .execute_unprepared(
                "ALTER TABLE app_groups ADD COLUMN server_id BIGINT NULL \
                 REFERENCES servers (id) ON DELETE RESTRICT",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared("ALTER TABLE app_groups DROP COLUMN server_id")
            .await?;
        drop_table(m, "servers").await
    }
}
