pub use super::_entities::app_volumes::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;

use super::FieldError;

/// An app's volumes, by name.
///
/// # Errors
/// Database failure.
pub async fn for_app(db: &DatabaseConnection, app_id: i64) -> Result<Vec<Model>, DbErr> {
    use sea_orm::QueryOrder;
    Entity::find()
        .filter(Column::AppId.eq(app_id))
        .order_by_asc(Column::Name)
        .all(db)
        .await
}

/// Add a volume to `app`; it mounts on the next deploy. `Ok(Err)` says why
/// not: a bad name or path, or one it already has.
///
/// # Errors
/// Database failure.
pub async fn add(
    db: &DatabaseConnection,
    app: &super::apps::Model,
    name: &str,
    mount_path: &str,
) -> Result<Result<Model, String>, DbErr> {
    use sea_orm::ActiveValue::Set;
    let (name, path) = (name.trim(), mount_path.trim());
    if let Err(e) = validate_name(name).and_then(|()| validate_mount(path)) {
        return Ok(Err(e.to_string()));
    }
    for v in for_app(db, app.id).await? {
        if v.name == name {
            return Ok(Err(format!("{name} is already a volume of {}.", app.slug)));
        }
        if v.mount_path == path {
            return Ok(Err(format!("{path} is already mounted.")));
        }
    }
    let row = ActiveModel {
        app_id: Set(app.id),
        name: Set(name.to_string()),
        mount_path: Set(path.to_string()),
        ..Default::default()
    };
    Ok(Ok(row.insert(db).await?))
}

/// Stop mounting a volume, and whether there was one. Its data stays in
/// Docker.
///
/// # Errors
/// Database failure.
pub async fn remove(db: &DatabaseConnection, app_id: i64, name: &str) -> Result<bool, DbErr> {
    let gone = Entity::delete_many()
        .filter(Column::AppId.eq(app_id))
        .filter(Column::Name.eq(name))
        .exec(db)
        .await?;
    Ok(gone.rows_affected > 0)
}

/// The Docker volume behind an app's volume. `_` is in neither a slug nor
/// a volume name, so two apps never share one.
#[must_use]
pub fn docker_name(slug: &str, name: &str) -> String {
    format!("roolify-{slug}_{name}")
}

/// # Errors
/// When `name` is not 1 to 32 lowercase letters, digits or dashes.
pub fn validate_name(name: &str) -> Result<(), FieldError> {
    let ok = (1..=32).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-');
    if ok {
        Ok(())
    } else {
        Err(FieldError(
            "Use 1 to 32 lowercase letters, digits or dashes.",
        ))
    }
}

/// # Errors
/// When `path` is not an absolute path without `..`, `:` or spaces.
pub fn validate_mount(path: &str) -> Result<(), FieldError> {
    let ok = path.starts_with('/')
        && path != "/"
        && !path.split('/').any(|p| p == "..")
        && !path.chars().any(|c| c == ':' || c.is_whitespace());
    if ok {
        Ok(())
    } else {
        Err(FieldError("Use an absolute path like /data."))
    }
}
