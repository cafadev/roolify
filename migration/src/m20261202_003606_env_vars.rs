use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        create_table(
            m,
            "env_vars",
            &[
                ("id", ColType::PkAuto),
                ("key", ColType::String),
                ("value_sealed", ColType::Blob),
            ],
            &[("app", "")],
        )
        .await?;
        m.create_index(
            Index::create()
                .name("idx_env_vars_app_key")
                .table(Alias::new("env_vars"))
                .col(Alias::new("app_id"))
                .col(Alias::new("key"))
                .unique()
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "env_vars").await
    }
}
