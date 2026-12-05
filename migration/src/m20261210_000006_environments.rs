use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// Every project gets "production" and every existing App lands in it.
/// No container is touched.
const BACKFILL: [&str; 4] = [
    "ALTER TABLE app_groups ADD COLUMN environment_id BIGINT NULL",
    // What a clone could not copy, shown on the copy's page until dismissed.
    "ALTER TABLE app_groups ADD COLUMN clone_report TEXT NULL",
    "INSERT INTO environments (created_at, updated_at, project_id, name)
     SELECT CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, id, 'production' FROM projects",
    "UPDATE app_groups SET environment_id =
       (SELECT e.id FROM environments e WHERE e.project_id = app_groups.project_id)",
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        create_table(
            m,
            "environments",
            &[
                ("id", ColType::PkAuto),
                ("project_id", ColType::BigInteger),
                ("name", ColType::String),
                // When its variables last changed: Apps deployed before
                // then need a redeploy.
                ("vars_changed_at", ColType::TimestampWithTimeZoneNull),
            ],
            &[],
        )
        .await?;
        create_table(
            m,
            "environment_env_vars",
            &[
                ("id", ColType::PkAuto),
                ("environment_id", ColType::BigInteger),
                ("key", ColType::String),
                ("value_sealed", ColType::Blob),
            ],
            &[],
        )
        .await?;
        let db = m.get_connection();
        for sql in [
            "CREATE UNIQUE INDEX environments_name ON environments (project_id, name)",
            "CREATE UNIQUE INDEX environment_env_vars_key ON environment_env_vars (environment_id, key)",
        ]
        .iter()
        .chain(BACKFILL.iter())
        {
            db.execute_unprepared(sql).await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        for col in ["environment_id", "clone_report"] {
            m.get_connection()
                .execute_unprepared(&format!("ALTER TABLE app_groups DROP COLUMN {col}"))
                .await?;
        }
        for t in ["environment_env_vars", "environments"] {
            drop_table(m, t).await?;
        }
        Ok(())
    }
}
