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
        add_column(m, "apps", "adopted_container", ColType::StringNull).await?;
        // Its server (NULL: the panel host). A container is adopted once
        // per server, even by two requests at the same moment.
        add_column(m, "apps", "adopted_server_id", ColType::BigIntegerNull).await?;
        m.get_connection()
            .execute_unprepared(
                "CREATE UNIQUE INDEX apps_adopted_once ON apps \
                 (coalesce(adopted_server_id, 0), adopted_container) \
                 WHERE adopted_container IS NOT NULL",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        m.get_connection()
            .execute_unprepared("DROP INDEX IF EXISTS apps_adopted_once")
            .await?;
        remove_column(m, "apps", "adopted_server_id").await?;
        remove_column(m, "apps", "adopted_container").await
    }
}
