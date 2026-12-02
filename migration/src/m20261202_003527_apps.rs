use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        create_table(
            m,
            "apps",
            &[
                ("id", ColType::PkAuto),
                ("slug", ColType::StringUniq),
                ("image", ColType::String),
                ("port", ColType::Integer),
                ("domain", ColType::StringNull),
                ("health_path", ColType::StringNull),
                ("current_deployment_id", ColType::IntegerNull),
            ],
            &[],
        )
        .await?;
        m.create_index(
            Index::create()
                .name("idx_apps_domain")
                .table(Alias::new("apps"))
                .col(Alias::new("domain"))
                .unique()
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "apps").await
    }
}
