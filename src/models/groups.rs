//! Apps: components that share a Docker network, env vars and one
//! "Deploy all". Stored in `app_groups`; the UI says "App".

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, PaginatorTrait, QueryFilter, QueryOrder,
};

pub use super::_entities::app_groups::{ActiveModel, Column, Entity, Model};
use super::_entities::{apps, group_deployments, group_env_vars};

#[async_trait::async_trait]
impl sea_orm::ActiveModelBehavior for ActiveModel {
    /// A new App lands in its project's first environment unless told
    /// otherwise. Every insert site goes through here.
    async fn before_save<C>(mut self, db: &C, insert: bool) -> Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        use sea_orm::ActiveValue::NotSet;
        crate::scope::check_save(&self.project_id, insert)?;
        if insert && matches!(self.environment_id, NotSet | Set(None)) {
            let project_id = match &self.project_id {
                Set(p) => *p,
                _ => super::projects::DEFAULT_ID,
            };
            let env = super::environments::default_for(db, project_id).await?;
            self.environment_id = Set(Some(env.id));
        }
        Ok(self)
    }
}

/// The private network of an App: its components reach each other there
/// by their short names.
#[must_use]
pub fn network(group_id: i64) -> String {
    format!("{NETWORK_PREFIX}{group_id}")
}

/// What every App network's name starts with.
pub const NETWORK_PREFIX: &str = "roolify-app-";

/// # Errors
/// Database failure.
pub async fn find_by_slug(db: &DatabaseConnection, slug: &str) -> Result<Option<Model>, DbErr> {
    Entity::find().filter(Column::Slug.eq(slug)).one(db).await
}

/// Why a form that adds a service came back without an App.
pub const PICK_ONE: &str = "Pick the App it belongs to, or create one first.";

/// The Apps of a project a service can join, for a form's select. A preview
/// is a copy that comes and goes, so it takes none.
///
/// # Errors
/// Database failure.
pub async fn choices(
    db: &DatabaseConnection,
    project_id: i64,
    selected: &str,
) -> Result<Vec<serde_json::Value>, DbErr> {
    Ok(Entity::find()
        .filter(Column::ProjectId.eq(project_id))
        .filter(Column::PreviewOf.is_null())
        .order_by_asc(Column::Name)
        .all(db)
        .await?
        .into_iter()
        .map(
            |g| serde_json::json!({"slug": g.slug, "name": g.name, "selected": g.slug == selected}),
        )
        .collect())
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

/// Whether a component of the App runs an admin's Compose file as written
/// (see `apps::Model::admin_only`): whatever reaches it through `${VAR}`
/// is for admins to set.
///
/// # Errors
/// Database failure.
/// Whether a component of the App has its public port open.
///
/// # Errors
/// Database failure.
pub async fn public_port_open(db: &DatabaseConnection, group_id: i64) -> Result<bool, DbErr> {
    Ok(components(db, group_id)
        .await?
        .iter()
        .any(|c| c.public_port.is_some()))
}

pub async fn admin_only(db: &DatabaseConnection, group_id: i64) -> Result<bool, DbErr> {
    Ok(components(db, group_id)
        .await?
        .iter()
        .any(apps::Model::admin_only))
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

/// Put the App of `component` in its project's environment `name`. An
/// empty or unknown name leaves it in the project's first one.
///
/// # Errors
/// Database failure.
pub async fn place(
    db: &DatabaseConnection,
    component: &apps::Model,
    name: &str,
) -> Result<(), DbErr> {
    let (Some(group_id), false) = (component.group_id, name.is_empty()) else {
        return Ok(());
    };
    if let Some(env) = super::environments::find(db, component.project_id, name).await? {
        ActiveModel {
            id: sea_orm::ActiveValue::Unchanged(group_id),
            environment_id: Set(Some(env.id)),
            ..Default::default()
        }
        .update(db)
        .await?;
    }
    Ok(())
}
