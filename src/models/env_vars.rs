pub use super::_entities::env_vars::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;
pub type EnvVars = Entity;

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

/// An app's env vars, by key. Values stay sealed.
///
/// # Errors
/// Database failure.
pub async fn for_app(db: &DatabaseConnection, app_id: i64) -> Result<Vec<Model>, DbErr> {
    use sea_orm::QueryOrder;
    Entity::find()
        .filter(Column::AppId.eq(app_id))
        .order_by_asc(Column::Key)
        .all(db)
        .await
}

/// Insert or replace one env var.
///
/// # Errors
/// Database failure.
pub async fn upsert(
    db: &DatabaseConnection,
    app_id: i64,
    key: &str,
    sealed: Vec<u8>,
) -> Result<(), DbErr> {
    use sea_orm::ActiveValue::Set;
    let existing = Entity::find()
        .filter(Column::AppId.eq(app_id))
        .filter(Column::Key.eq(key))
        .one(db)
        .await?;
    match existing {
        Some(row) => {
            let mut row: ActiveModel = row.into();
            row.value_sealed = Set(sealed);
            row.update(db).await?;
        }
        None => {
            ActiveModel {
                app_id: Set(app_id),
                key: Set(key.into()),
                value_sealed: Set(sealed),
                ..Default::default()
            }
            .insert(db)
            .await?;
        }
    }
    Ok(())
}

/// # Errors
/// Database failure.
pub async fn remove(db: &DatabaseConnection, app_id: i64, key: &str) -> Result<(), DbErr> {
    Entity::delete_many()
        .filter(Column::AppId.eq(app_id))
        .filter(Column::Key.eq(key))
        .exec(db)
        .await?;
    Ok(())
}

use std::sync::LazyLock;

use super::FieldError;

static KEY: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Z_][A-Z0-9_]*$").unwrap());

/// # Errors
/// When `key` is not an upper-case shell variable name.
pub fn validate_key(key: &str) -> Result<(), FieldError> {
    if KEY.is_match(key) {
        Ok(())
    } else {
        Err(FieldError(
            "Use upper-case letters, digits and _, not starting with a digit.",
        ))
    }
}
