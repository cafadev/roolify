pub use super::_entities::deployment_logs::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;
pub type DeploymentLogs = Entity;

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

// implement your read-oriented logic here
impl Model {}

// implement your write-oriented logic here
impl ActiveModel {}

// implement your custom finders, selectors oriented logic here
impl Entity {}

use sea_orm::{ConnectionTrait, QueryOrder};

/// Lines stored per deployment before the log is cut.
pub const MAX_LINES: i64 = 5000;
pub const TRUNCATED: &str = "[log truncated]";

/// Store `line` as the next line of the deployment's log and return its seq.
/// Line 5,001 becomes `[log truncated]`; later lines are dropped and return
/// `None`.
///
/// # Errors
/// Database failure.
pub async fn append(
    db: &DatabaseConnection,
    deployment_id: i64,
    line: &str,
) -> Result<Option<i64>, DbErr> {
    // One statement, not read-then-write in a transaction: SQLite refuses a
    // write from a transaction whose read snapshot went stale (code 517,
    // "database is locked") whenever another writer, such as the metrics
    // sampler, commits in between. That failed real deploys.
    let stmt = sea_orm::Statement::from_sql_and_values(
        db.get_database_backend(),
        "INSERT INTO deployment_logs (deployment_id, seq, line) \
         SELECT $1, n, CASE WHEN n > $2 THEN $3 ELSE $4 END \
         FROM (SELECT COALESCE(MAX(seq), 0) + 1 AS n FROM deployment_logs WHERE deployment_id = $1) \
         WHERE n <= $2 + 1 \
         RETURNING seq",
        [
            deployment_id.into(),
            MAX_LINES.into(),
            TRUNCATED.into(),
            line.into(),
        ],
    );
    let row = db.query_one_raw(stmt).await?;
    row.map(|r| r.try_get::<i64>("", "seq")).transpose()
}

/// Lines with a seq greater than `after_seq`, oldest first.
///
/// # Errors
/// Database failure.
pub async fn since(
    db: &DatabaseConnection,
    deployment_id: i64,
    after_seq: i64,
) -> Result<Vec<Model>, DbErr> {
    Entity::find()
        .filter(Column::DeploymentId.eq(deployment_id))
        .filter(Column::Seq.gt(after_seq))
        .order_by_asc(Column::Seq)
        .all(db)
        .await
}
