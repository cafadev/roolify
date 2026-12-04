//! Apps: components that share a Docker network, env vars and one
//! "Deploy all". Stored in `app_groups`; the UI says "App".

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
};

pub use super::_entities::app_groups::{ActiveModel, Column, Entity, Model};
use super::_entities::{apps, group_deployments, group_env_vars};

/// The private network of an App: its components reach each other there
/// by their short names.
#[must_use]
pub fn network(group_id: i64) -> String {
    format!("roolify-app-{group_id}")
}

/// # Errors
/// Database failure.
pub async fn find_by_slug(db: &DatabaseConnection, slug: &str) -> Result<Option<Model>, DbErr> {
    Entity::find().filter(Column::Slug.eq(slug)).one(db).await
}

/// The App's components, by name.
///
/// # Errors
/// Database failure.
pub async fn components(db: &DatabaseConnection, group_id: i64) -> Result<Vec<apps::Model>, DbErr> {
    apps::Entity::find()
        .filter(apps::Column::GroupId.eq(group_id))
        .order_by_asc(apps::Column::Name)
        .all(db)
        .await
}

/// Remove an App, its env vars and its deploy records once it has no
/// component left.
///
/// # Errors
/// Database failure.
pub async fn delete_if_empty<C: ConnectionTrait>(db: &C, group_id: i64) -> Result<(), DbErr> {
    let left = apps::Entity::find()
        .filter(apps::Column::GroupId.eq(group_id))
        .count(db)
        .await?;
    if left > 0 {
        return Ok(());
    }
    group_env_vars::Entity::delete_many()
        .filter(group_env_vars::Column::GroupId.eq(group_id))
        .exec(db)
        .await?;
    group_deployments::Entity::delete_many()
        .filter(group_deployments::Column::GroupId.eq(group_id))
        .exec(db)
        .await?;
    Entity::delete_by_id(group_id).exec(db).await?;
    Ok(())
}

/// An App's env vars, by key. Values stay sealed.
///
/// # Errors
/// Database failure.
pub async fn env(
    db: &DatabaseConnection,
    group_id: i64,
) -> Result<Vec<group_env_vars::Model>, DbErr> {
    group_env_vars::Entity::find()
        .filter(group_env_vars::Column::GroupId.eq(group_id))
        .order_by_asc(group_env_vars::Column::Key)
        .all(db)
        .await
}

/// Insert or replace one App env var.
///
/// # Errors
/// Database failure.
pub async fn env_upsert(
    db: &DatabaseConnection,
    group_id: i64,
    key: &str,
    sealed: Vec<u8>,
) -> Result<(), DbErr> {
    let existing = group_env_vars::Entity::find()
        .filter(group_env_vars::Column::GroupId.eq(group_id))
        .filter(group_env_vars::Column::Key.eq(key))
        .one(db)
        .await?;
    match existing {
        Some(row) => {
            let mut row: group_env_vars::ActiveModel = row.into();
            row.value_sealed = Set(sealed);
            row.updated_at = Set(chrono::Utc::now().into());
            row.update(db).await?;
        }
        None => {
            group_env_vars::ActiveModel {
                group_id: Set(group_id),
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
pub async fn env_remove(db: &DatabaseConnection, group_id: i64, key: &str) -> Result<(), DbErr> {
    group_env_vars::Entity::delete_many()
        .filter(group_env_vars::Column::GroupId.eq(group_id))
        .filter(group_env_vars::Column::Key.eq(key))
        .exec(db)
        .await?;
    Ok(())
}
