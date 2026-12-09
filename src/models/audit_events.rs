//! The audit log: who changed what, on which target, when and from where.
//! Rows are only ever added; the database refuses updates, and deletes of
//! rows younger than [`KEPT_DAYS`]. Values (passwords, variables, tokens)
//! are never written here, only names.

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, QueryFilter, QueryOrder, QuerySelect,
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

/// What Settings > Audit log filters by. An empty field matches every row;
/// `who` and `action` match part of the text, `from` and `to` are UTC days
/// (`YYYY-MM-DD`), both included.
#[derive(Debug, Default, Clone, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct Filter {
    pub who: String,
    pub action: String,
    pub from: String,
    pub to: String,
}

fn day(field: &str, v: &str) -> loco_rs::Result<Option<chrono::NaiveDate>> {
    let v = v.trim();
    if v.is_empty() {
        return Ok(None);
    }
    chrono::NaiveDate::parse_from_str(v, "%Y-%m-%d")
        .map(Some)
        .map_err(|_| loco_rs::Error::BadRequest(format!("{field}: use a date like 2026-12-31")))
}

/// The rows `f` matches, newest first, at most `limit` of them.
///
/// # Errors
/// A date that is not `YYYY-MM-DD`, or a database failure.
pub async fn matching(
    db: &DatabaseConnection,
    f: &Filter,
    limit: Option<u64>,
) -> loco_rs::Result<Vec<Model>> {
    let mut q = Entity::find().order_by_desc(Column::Id).limit(limit);
    if !f.who.trim().is_empty() {
        q = q.filter(Column::Actor.contains(f.who.trim()));
    }
    if !f.action.trim().is_empty() {
        q = q.filter(Column::Action.contains(f.action.trim()));
    }
    // `created_at` is SQLite's text (`2026-12-31 23:59:59`): compared as text.
    if let Some(from) = day("from", &f.from)? {
        q = q.filter(Column::CreatedAt.gte(format!("{from} 00:00:00")));
    }
    if let Some(to) = day("to", &f.to)?.and_then(|d| d.succ_opt()) {
        q = q.filter(Column::CreatedAt.lt(format!("{to} 00:00:00")));
    }
    Ok(q.all(db).await?)
}
