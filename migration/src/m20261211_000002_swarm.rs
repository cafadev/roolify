use sea_orm_migration::prelude::*;

#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
    async fn up(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        // The server is a Swarm manager: components that can run as
        // services deploy as services there.
        db.execute_unprepared(
            "ALTER TABLE servers ADD COLUMN swarm BOOLEAN NOT NULL DEFAULT false",
        )
        .await?;
        // Copies of a component run as a Swarm service.
        db.execute_unprepared("ALTER TABLE apps ADD COLUMN replicas INTEGER NOT NULL DEFAULT 1")
            .await?;
        Ok(())
    }

    async fn down(&self, m: &SchemaManager) -> Result<(), DbErr> {
        let db = m.get_connection();
        db.execute_unprepared("ALTER TABLE apps DROP COLUMN replicas")
            .await?;
        db.execute_unprepared("ALTER TABLE servers DROP COLUMN swarm")
            .await?;
        Ok(())
    }
}
