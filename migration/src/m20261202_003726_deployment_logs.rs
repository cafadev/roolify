use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        create_table(
            m,
            "deployment_logs",
            &[
                ("id", ColType::PkAuto),
                ("seq", ColType::Integer),
                ("line", ColType::Text),
            ],
            &[("deployment", "")],
        )
        .await?;
        m.create_index(
            Index::create()
                .name("idx_deployment_logs_seq")
                .table(Alias::new("deployment_logs"))
                .col(Alias::new("deployment_id"))
                .col(Alias::new("seq"))
                .unique()
                .to_owned(),
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "deployment_logs").await
    }
}
