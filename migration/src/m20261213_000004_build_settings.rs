use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

/// How a Git component builds: the folder of the repository it builds in,
/// its Dockerfile, build args (`KEY=VALUE` lines) and build secrets (the
/// same lines, sealed with the panel key).
const COLUMNS: [(&str, &str); 4] = [
    ("build_dir", "TEXT"),
    ("dockerfile", "TEXT"),
    ("build_args", "TEXT"),
    ("build_secrets", "BLOB"),
];

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for (col, ty) in COLUMNS {
            db.execute_unprepared(&format!("ALTER TABLE apps ADD COLUMN {col} {ty} NULL"))
                .await?;
        }
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        for (col, _) in COLUMNS {
            db.execute_unprepared(&format!("ALTER TABLE apps DROP COLUMN {col}"))
                .await?;
        }
        Ok(())
    }
}
