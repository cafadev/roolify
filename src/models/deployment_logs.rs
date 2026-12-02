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

use sea_orm::{QueryOrder, QuerySelect, TransactionTrait};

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
    let txn = db.begin().await?;
    let last: Option<i64> = Entity::find()
        .select_only()
        .column_as(Column::Seq.max(), "max")
        .filter(Column::DeploymentId.eq(deployment_id))
        .into_tuple::<Option<i64>>()
        .one(&txn)
        .await?
        .flatten();
    let seq = last.unwrap_or(0) + 1;
    let line = match seq {
        s if s <= MAX_LINES => line,
        s if s == MAX_LINES + 1 => TRUNCATED,
        _ => return Ok(None),
    };
    ActiveModel {
        deployment_id: sea_orm::ActiveValue::Set(deployment_id),
        seq: sea_orm::ActiveValue::Set(seq),
        line: sea_orm::ActiveValue::Set(line.to_string()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok(Some(seq))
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
