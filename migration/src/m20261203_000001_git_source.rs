use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

const UP: [&str; 7] = [
    "ALTER TABLE apps ADD COLUMN git_url TEXT NULL",
    "ALTER TABLE apps ADD COLUMN git_branch TEXT NULL",
    "ALTER TABLE apps ADD COLUMN deploy_key BLOB NULL",
    "ALTER TABLE apps ADD COLUMN deploy_key_pub TEXT NULL",
    "ALTER TABLE apps ADD COLUMN webhook_secret BLOB NULL",
    "ALTER TABLE deployments ADD COLUMN source TEXT NOT NULL DEFAULT 'image'",
    "ALTER TABLE deployments ADD COLUMN commit_sha TEXT NULL",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for sql in UP {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for col in [
            "apps DROP COLUMN git_url",
            "apps DROP COLUMN git_branch",
            "apps DROP COLUMN deploy_key",
            "apps DROP COLUMN deploy_key_pub",
            "apps DROP COLUMN webhook_secret",
            "deployments DROP COLUMN source",
            "deployments DROP COLUMN commit_sha",
        ] {
            db.execute_unprepared(&format!("ALTER TABLE {col}")).await?;
        }
        Ok(())
    }
}
