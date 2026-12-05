//! Who opened a terminal, on which component, and for how long. Typed input
//! is never stored.

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, QuerySelect,
};
use serde::Serialize;

pub use super::_entities::terminal_sessions::{ActiveModel, Column, Entity, Model};

/// How many sessions Settings lists.
pub const SHOWN: u64 = 100;
/// How many sessions are kept; opening one drops the oldest beyond this.
pub const KEPT: u64 = 1000;

/// Record a session starting now, and forget all but the last [`KEPT`].
///
/// # Errors
/// Database failure.
pub async fn open(
    db: &DatabaseConnection,
    user_email: &str,
    component: &str,
) -> Result<Model, DbErr> {
    let row = ActiveModel {
        user_email: Set(user_email.to_string()),
        component: Set(component.to_string()),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Entity::delete_many()
        .filter(Column::Id.lte(row.id - i64::try_from(KEPT).unwrap_or(i64::MAX)))
        .exec(db)
        .await?;
    Ok(row)
}

/// Record that session `id` ended now.
///
/// # Errors
/// Database failure.
pub async fn close(db: &DatabaseConnection, id: i64) -> Result<(), DbErr> {
    ActiveModel {
        id: Set(id),
        ended_at: Set(Some(chrono::Utc::now().into())),
        ..Default::default()
    }
    .update(db)
    .await
    .map(|_| ())
}

/// A session as Settings lists it.
#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub id: i64,
    /// Open in this panel run; the caller knows, the database does not.
    pub live: bool,
    pub user: String,
    pub component: String,
    pub started: String,
    /// `None` while open, or when a restart cut it short.
    pub duration: Option<String>,
}

/// "1h 2m", "3m 4s", "5s".
fn duration(secs: i64) -> String {
    let (h, m, s) = (secs / 3600, secs % 3600 / 60, secs % 60);
    if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

/// The last [`SHOWN`] sessions, newest first.
///
/// # Errors
/// Database failure.
pub async fn recent(db: &DatabaseConnection) -> Result<Vec<Row>, DbErr> {
    let rows = Entity::find()
        .order_by_desc(Column::Id)
        .limit(SHOWN)
        .all(db)
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| Row {
            id: r.id,
            live: false,
            duration: r
                .ended_at
                .map(|end| duration((end - r.created_at).num_seconds().max(0))),
            started: r.created_at.format("%Y-%m-%d %H:%M:%S").to_string(),
            user: r.user_email,
            component: r.component,
        })
        .collect())
}
