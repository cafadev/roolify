//! Environments split a project's Apps, like production and staging. Each
//! has variables every App in it receives, under the App's own.

use std::collections::HashSet;

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DatabaseConnection, DbErr,
    EntityTrait, QueryFilter, QueryOrder, QuerySelect, TransactionTrait,
};

pub use super::_entities::environments::{ActiveModel, Column, Entity, Model};
use super::_entities::{app_groups, apps, deployments, environment_env_vars};

/// The environment every project starts with.
pub const DEFAULT_NAME: &str = "production";

/// A project's environments, the first one first.
///
/// # Errors
/// Database failure.
pub async fn for_project<C: ConnectionTrait>(db: &C, project_id: i64) -> Result<Vec<Model>, DbErr> {
    Entity::find()
        .filter(Column::ProjectId.eq(project_id))
        .order_by_asc(Column::Id)
        .all(db)
        .await
}

/// The project's first environment, made when it has none.
///
/// # Errors
/// Database failure.
pub async fn default_for<C: ConnectionTrait>(db: &C, project_id: i64) -> Result<Model, DbErr> {
    if let Some(e) = for_project(db, project_id).await?.into_iter().next() {
        return Ok(e);
    }
    ActiveModel {
        project_id: Set(project_id),
        name: Set(DEFAULT_NAME.into()),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// # Errors
/// Database failure.
pub async fn find(
    db: &DatabaseConnection,
    project_id: i64,
    name: &str,
) -> Result<Option<Model>, DbErr> {
    Entity::find()
        .filter(Column::ProjectId.eq(project_id))
        .filter(Column::Name.eq(name))
        .one(db)
        .await
}

/// Add an environment to a project. Names follow the App name rules and
/// are unique in their project.
///
/// # Errors
/// `Err(Ok(message))` for an invalid or taken name, `Err(Err(db))` for
/// database failure.
pub async fn create(
    db: &DatabaseConnection,
    project_id: i64,
    name: &str,
) -> Result<Model, Result<String, DbErr>> {
    let name = name.trim();
    super::apps::validate_slug(name).map_err(|e| Ok(e.to_string()))?;
    if find(db, project_id, name).await.map_err(Err)?.is_some() {
        return Err(Ok(format!("{name} already exists in this project.")));
    }
    ActiveModel {
        project_id: Set(project_id),
        name: Set(name.into()),
        ..Default::default()
    }
    .insert(db)
    .await
    .map_err(Err)
}

/// Delete an environment and its variables. `Ok(Err)` says why not: it has
/// Apps, or it is its project's only one.
///
/// # Errors
/// Database failure.
pub async fn delete(db: &DatabaseConnection, e: &Model) -> Result<Result<(), &'static str>, DbErr> {
    let txn = db.begin().await?;
    if !group_ids(&txn, e.id).await?.is_empty() {
        return Ok(Err("Delete its Apps first."));
    }
    if for_project(&txn, e.project_id).await?.len() < 2 {
        return Ok(Err("A project keeps at least one environment."));
    }
    drop_rows(&txn, e.id).await?;
    txn.commit().await?;
    Ok(Ok(()))
}

/// Delete the rows of environment `env_id`, unchecked.
///
/// # Errors
/// Database failure.
pub(super) async fn drop_rows<C: ConnectionTrait>(db: &C, env_id: i64) -> Result<(), DbErr> {
    environment_env_vars::Entity::delete_many()
        .filter(environment_env_vars::Column::EnvironmentId.eq(env_id))
        .exec(db)
        .await?;
    Entity::delete_by_id(env_id).exec(db).await?;
    Ok(())
}

/// An environment's variables, by key. Values stay sealed.
///
/// # Errors
/// Database failure.
pub async fn env(
    db: &DatabaseConnection,
    env_id: i64,
) -> Result<Vec<environment_env_vars::Model>, DbErr> {
    environment_env_vars::Entity::find()
        .filter(environment_env_vars::Column::EnvironmentId.eq(env_id))
        .order_by_asc(environment_env_vars::Column::Key)
        .all(db)
        .await
}

/// Insert or replace one variable, and note the change.
///
/// # Errors
/// Database failure.
pub async fn env_upsert(
    db: &DatabaseConnection,
    env_id: i64,
    key: &str,
    sealed: Vec<u8>,
) -> Result<(), DbErr> {
    let existing = environment_env_vars::Entity::find()
        .filter(environment_env_vars::Column::EnvironmentId.eq(env_id))
        .filter(environment_env_vars::Column::Key.eq(key))
        .one(db)
        .await?;
    match existing {
        Some(row) => {
            let mut row: environment_env_vars::ActiveModel = row.into();
            row.value_sealed = Set(sealed);
            row.updated_at = Set(chrono::Utc::now().into());
            row.update(db).await?;
        }
        None => {
            environment_env_vars::ActiveModel {
                environment_id: Set(env_id),
                key: Set(key.into()),
                value_sealed: Set(sealed),
                ..Default::default()
            }
            .insert(db)
            .await?;
        }
    }
    changed(db, env_id).await
}

/// Remove one variable, and note the change.
///
/// # Errors
/// Database failure.
pub async fn env_remove(db: &DatabaseConnection, env_id: i64, key: &str) -> Result<(), DbErr> {
    let gone = environment_env_vars::Entity::delete_many()
        .filter(environment_env_vars::Column::EnvironmentId.eq(env_id))
        .filter(environment_env_vars::Column::Key.eq(key))
        .exec(db)
        .await?;
    if gone.rows_affected > 0 {
        changed(db, env_id).await?;
    }
    Ok(())
}

async fn changed(db: &DatabaseConnection, env_id: i64) -> Result<(), DbErr> {
    ActiveModel {
        id: sea_orm::ActiveValue::Unchanged(env_id),
        // Full precision: a deploy stamped in the same second (whole
        // seconds in SQLite) counts as older, so it is flagged.
        vars_changed_at: Set(Some(chrono::Utc::now().into())),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

/// Whether an App in environment `env_id`, previews included, runs an
/// admin's Compose file as written: its variables reach that file too.
///
/// # Errors
/// Database failure.
pub async fn admin_only(db: &DatabaseConnection, env_id: i64) -> Result<bool, DbErr> {
    for g in group_ids(db, env_id).await? {
        if super::groups::admin_only(db, g).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether a component in `env` has its public port open.
///
/// # Errors
/// Database failure.
pub async fn public_port_open(db: &DatabaseConnection, env_id: i64) -> Result<bool, DbErr> {
    for g in group_ids(db, env_id).await? {
        if super::groups::public_port_open(db, g).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn group_ids<C: ConnectionTrait>(db: &C, env_id: i64) -> Result<Vec<i64>, DbErr> {
    app_groups::Entity::find()
        .filter(app_groups::Column::EnvironmentId.eq(env_id))
        .select_only()
        .column(app_groups::Column::Id)
        .into_tuple()
        .all(db)
        .await
}

/// The Apps of `env` deployed before its variables last changed: they run
/// with old values until their next deploy. An App never deployed is not
/// listed; its first deploy reads the new values. Only a deploy that
/// replaced the App's running containers counts: a skipped push, a job run
/// or a failed deploy applied nothing.
///
/// # Errors
/// Database failure.
pub async fn needs_redeploy(db: &DatabaseConnection, env: &Model) -> Result<HashSet<i64>, DbErr> {
    let Some(changed_at) = env.vars_changed_at else {
        return Ok(HashSet::new());
    };
    let groups: Vec<i64> = app_groups::Entity::find()
        .filter(app_groups::Column::EnvironmentId.eq(env.id))
        .select_only()
        .column(app_groups::Column::Id)
        .into_tuple()
        .all(db)
        .await?;
    let mut out = HashSet::new();
    for g in groups {
        let members: Vec<i64> = apps::Entity::find()
            .filter(apps::Column::GroupId.eq(g))
            .select_only()
            .column(apps::Column::Id)
            .into_tuple()
            .all(db)
            .await?;
        let last = deployments::Entity::find()
            .filter(deployments::Column::AppId.is_in(members))
            .filter(deployments::Column::Status.eq("succeeded"))
            .filter(deployments::Column::Source.is_not_in(crate::deploy::RUN_SOURCES))
            .order_by_desc(deployments::Column::CreatedAt)
            .one(db)
            .await?;
        if last.is_some_and(|d| d.created_at < changed_at) {
            out.insert(g);
        }
    }
    Ok(out)
}
