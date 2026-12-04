//! Config files a component mounts, written by the panel at each deploy.

use super::_entities::component_files::Column;
pub use super::_entities::component_files::{ActiveModel, Entity, Model};
use sea_orm::{ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter, QueryOrder};

/// A component's files, by path.
///
/// # Errors
/// Database failure.
pub async fn for_app(db: &DatabaseConnection, app_id: i64) -> Result<Vec<Model>, DbErr> {
    Entity::find()
        .filter(Column::AppId.eq(app_id))
        .order_by_asc(Column::Path)
        .all(db)
        .await
}
