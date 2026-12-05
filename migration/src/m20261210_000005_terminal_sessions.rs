use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // Who had a shell where, and for how long. Names, not ids, so the
        // record outlives the user and the component. Typed input is never
        // stored. `created_at` is the start.
        create_table(
            m,
            "terminal_sessions",
            &[
                ("id", ColType::PkAuto),
                ("user_email", ColType::String),
                ("component", ColType::String),
                ("ended_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "terminal_sessions").await
    }
}
