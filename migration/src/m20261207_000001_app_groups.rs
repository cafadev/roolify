use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Columns added to existing tables. `apps` keeps its name and now holds
/// components; `group_id` is guaranteed by the model, not by SQLite.
const COLUMNS: [&str; 8] = [
    "ALTER TABLE apps ADD COLUMN group_id BIGINT NULL",
    "ALTER TABLE apps ADD COLUMN name TEXT NULL",
    "ALTER TABLE apps ADD COLUMN role TEXT NOT NULL DEFAULT 'public'",
    "ALTER TABLE apps ADD COLUMN command TEXT NULL",
    "ALTER TABLE apps ADD COLUMN image_from BIGINT NULL",
    "ALTER TABLE apps ADD COLUMN one_at_a_time BOOLEAN NOT NULL DEFAULT FALSE",
    "ALTER TABLE apps ADD COLUMN grace_secs BIGINT NOT NULL DEFAULT 30",
    "ALTER TABLE deployments ADD COLUMN group_deployment_id BIGINT NULL",
];

/// Every existing app becomes the only component of an App with its slug.
/// No container is touched.
const BACKFILL: [&str; 2] = [
    "INSERT INTO app_groups (created_at, updated_at, project_id, name, slug)
     SELECT created_at, updated_at, project_id, slug, slug FROM apps",
    "UPDATE apps SET
       group_id = (SELECT g.id FROM app_groups g WHERE g.slug = apps.slug),
       name = slug,
       role = CASE
         WHEN kind IN ('postgres', 'mysql', 'redis', 'mongodb') THEN 'internal'
         WHEN kind = 'compose' AND compose_service IS NULL THEN 'internal'
         ELSE 'public'
       END",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        create_table(
            m,
            "app_groups",
            &[
                ("id", ColType::PkAuto),
                ("project_id", ColType::BigInteger),
                ("name", ColType::String),
                ("slug", ColType::StringUniq),
            ],
            &[],
        )
        .await?;
        create_table(
            m,
            "group_env_vars",
            &[
                ("id", ColType::PkAuto),
                ("group_id", ColType::BigInteger),
                ("key", ColType::String),
                ("value_sealed", ColType::Blob),
            ],
            &[],
        )
        .await?;
        create_table(
            m,
            "group_deployments",
            &[
                ("id", ColType::PkAuto),
                ("group_id", ColType::BigInteger),
                ("status", ColType::String),
                ("error", ColType::TextNull),
                ("finished_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await?;
        let db = m.get_connection();
        db.execute_unprepared(
            "CREATE UNIQUE INDEX group_env_vars_key ON group_env_vars (group_id, key)",
        )
        .await?;
        for sql in COLUMNS.iter().chain(BACKFILL.iter()) {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for col in [
            "apps DROP COLUMN group_id",
            "apps DROP COLUMN name",
            "apps DROP COLUMN role",
            "apps DROP COLUMN command",
            "apps DROP COLUMN image_from",
            "apps DROP COLUMN one_at_a_time",
            "apps DROP COLUMN grace_secs",
            "deployments DROP COLUMN group_deployment_id",
        ] {
            db.execute_unprepared(&format!("ALTER TABLE {col}")).await?;
        }
        for t in ["group_deployments", "group_env_vars", "app_groups"] {
            drop_table(m, t).await?;
        }
        Ok(())
    }
}
