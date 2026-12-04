//! Apps: components that share a Docker network, env vars and one
//! "Deploy all". Stored in `app_groups`; the UI says "App".

use sea_orm::{ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder};

pub use super::_entities::app_groups::{ActiveModel, Column, Entity, Model};
use super::_entities::apps;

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
