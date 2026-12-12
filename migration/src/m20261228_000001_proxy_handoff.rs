use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // The other platform's proxy as it was before Caddy took 80/443:
        // its container name, the docker network Caddy reaches it on, and
        // Docker's create body to put it back. At most one row.
        create_table(
            m,
            "proxy_handoffs",
            &[
                ("id", ColType::PkAuto),
                ("fallback", ColType::StringUniq),
                ("network", ColType::String),
                ("record", ColType::Text),
            ],
            &[],
        )
        .await?;
        // Domains the other platform still answers, or Roolify once cut over.
        create_table(
            m,
            "fallback_domains",
            &[
                ("id", ColType::PkAuto),
                ("domain", ColType::StringUniq),
                ("served_by", ColType::String),
                // Coolify serves it on plain HTTP only: forwarded to its
                // HTTP entrypoint, no certificate.
                ("plain_http", ColType::BooleanWithDefault(false)),
            ],
            &[],
        )
        .await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "fallback_domains").await?;
        drop_table(m, "proxy_handoffs").await
    }
}
