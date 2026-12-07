//! The audit log: who changed what, on which target, when and from where.
//! Rows are only ever added; the database refuses updates, and deletes of
//! rows younger than [`KEPT_DAYS`]. Values (passwords, variables, tokens)
//! are never written here, only names.

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ConnectionTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryOrder, QuerySelect,
};

pub use super::_entities::audit_events::{ActiveModel, Column, Entity, Model};

/// How many days a row is kept.
pub const KEPT_DAYS: u32 = 90;
/// How many rows Settings lists.
pub const SHOWN: u64 = 200;

/// Add a row, and drop the rows past [`KEPT_DAYS`].
///
/// # Errors
/// Database failure.
pub async fn record(
    db: &DatabaseConnection,
    actor: &str,
    action: &str,
    target: &str,
    ip: Option<&str>,
) -> Result<(), DbErr> {
    ActiveModel {
        actor: Set(actor.to_string()),
        action: Set(action.to_string()),
        target: Set(target.to_string()),
        ip: Set(ip.map(str::to_string)),
        ..Default::default()
    }
    .insert(db)
    .await?;
    // `created_at` is SQLite's CURRENT_TIMESTAMP, so compare in its format.
    db.execute_unprepared(&format!(
        "DELETE FROM audit_events WHERE created_at < datetime('now', '-{KEPT_DAYS} days')"
    ))
    .await?;
    Ok(())
}

/// The last [`SHOWN`] rows, newest first.
///
/// # Errors
/// Database failure.
pub async fn recent(db: &DatabaseConnection) -> Result<Vec<Model>, DbErr> {
    Entity::find()
        .order_by_desc(Column::Id)
        .limit(SHOWN)
        .all(db)
        .await
}
