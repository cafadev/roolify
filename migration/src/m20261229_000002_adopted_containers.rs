use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // A database component bound to a container Roolify did not create
        // (Coolify's, say): its name. Set, a deploy would recreate it, so
        // deploys are refused until an Admin releases it.
        add_column(m, "apps", "adopted_container", ColType::StringNull).await
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        remove_column(m, "apps", "adopted_container").await
    }
}
