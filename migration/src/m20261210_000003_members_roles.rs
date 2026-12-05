use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        // A new row gets the least access; everyone here before roles existed
        // was the admin.
        db.execute_unprepared("ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'viewer'")
            .await?;
        db.execute_unprepared("UPDATE users SET role = 'admin'")
            .await?;
        // A token acts as its owner; the tokens made before owners existed
        // belong to the first admin.
        db.execute_unprepared("ALTER TABLE api_tokens ADD COLUMN user_id INTEGER NULL")
            .await?;
        db.execute_unprepared("UPDATE api_tokens SET user_id = (SELECT MIN(id) FROM users)")
            .await?;
        // Only the SHA-256 of an invite link's token is stored.
        create_table(
            m,
            "invites",
            &[
                ("id", ColType::PkAuto),
                ("email", ColType::String),
                ("role", ColType::String),
                ("token_hash", ColType::StringUniq),
                ("expires_at", ColType::TimestampWithTimeZone),
            ],
            &[],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "invites").await?;
        let db = m.get_connection();
        db.execute_unprepared("ALTER TABLE api_tokens DROP COLUMN user_id")
            .await?;
        db.execute_unprepared("ALTER TABLE users DROP COLUMN role")
            .await?;
        Ok(())
    }
}
