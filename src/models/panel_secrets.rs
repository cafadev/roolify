//! Panel-wide secrets by name (the GitHub token, sign-in providers), sealed
//! with the panel key.

use sea_orm::{
    sea_query::OnConflict, ActiveValue::Set, ColumnTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter,
};

pub use super::_entities::panel_secrets::{ActiveModel, Column, Entity, Model};
use crate::secrets::SecretKey;

/// The sealed value saved under `name`, if any.
///
/// # Errors
/// Database failure.
pub async fn sealed(db: &DatabaseConnection, name: &str) -> Result<Option<Vec<u8>>, DbErr> {
    Ok(Entity::find()
        .filter(Column::Name.eq(name))
        .one(db)
        .await?
        .map(|r| r.value_sealed))
}

/// Seal `value` under `name`, in place of any earlier value.
///
/// # Errors
/// Database failure.
pub async fn save(
    db: &DatabaseConnection,
    key: &SecretKey,
    name: &str,
    value: &str,
) -> Result<(), DbErr> {
    // One statement: a reader never sees "nothing saved" mid-save, and two
    // saves never collide on the name.
    Entity::insert(ActiveModel {
        name: Set(name.into()),
        value_sealed: Set(key.seal(value)),
        updated_at: Set(chrono::Utc::now().into()),
        ..Default::default()
    })
    .on_conflict(
        OnConflict::column(Column::Name)
            .update_columns([Column::ValueSealed, Column::UpdatedAt])
            .to_owned(),
    )
    .exec(db)
    .await?;
    Ok(())
}

/// # Errors
/// Database failure.
pub async fn delete(db: &DatabaseConnection, name: &str) -> Result<(), DbErr> {
    Entity::delete_many()
        .filter(Column::Name.eq(name))
        .exec(db)
        .await?;
    Ok(())
}

/// The names saved that start with `prefix`.
///
/// # Errors
/// Database failure.
pub async fn names(db: &DatabaseConnection, prefix: &str) -> Result<Vec<String>, DbErr> {
    Ok(Entity::find()
        .filter(Column::Name.starts_with(prefix))
        .all(db)
        .await?
        .into_iter()
        .map(|r| r.name)
        .collect())
}
