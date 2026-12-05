use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // One row per member who has, had or must set up a second factor.
        // The TOTP secret is sealed like env values; recovery codes are a
        // JSON array of SHA-256 hashes.
        create_table(
            m,
            "two_factors",
            &[
                ("id", ColType::PkAuto),
                ("secret_sealed", ColType::BlobNull),
                ("enabled", ColType::BooleanWithDefault(false)),
                ("must_enroll", ColType::BooleanWithDefault(false)),
                ("recovery_codes", ColType::TextWithDefault("[]".into())),
                ("last_step", ColType::BigIntegerNull),
                // Unix milliseconds: sessions signed in earlier are ended.
                ("sessions_after", ColType::BigIntegerNull),
            ],
            &[("user", "")],
        )
        .await?;
        m.create_index(
            Index::create()
                .name("idx_two_factors_user")
                .table(Alias::new("two_factors"))
                .col(Alias::new("user_id"))
                .unique()
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "two_factors").await
    }
}
