use loco_rs::schema::*;
use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        // What an import made: the platform (`source`, `host`), the item's
        // `kind` and its id there (`key`), and the component it became.
        // A second import of the same item finds it here and skips it.
        create_table(
            m,
            "import_origins",
            &[
                ("id", ColType::PkAuto),
                ("source", ColType::String),
                ("host", ColType::String),
                ("kind", ColType::String),
                ("key", ColType::String),
                ("target_id", ColType::BigInteger),
            ],
            &[],
        )
        .await?;
        m.get_connection()
            .execute_unprepared(
                "CREATE UNIQUE INDEX idx_import_origins_item \
                 ON import_origins (source, host, kind, key)",
            )
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        drop_table(m, "import_origins").await
    }
}
