//! Logins for private image registries. Each login belongs to one registry
//! host and reaches only the pulls of images on that host.

use loco_rs::{Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, EntityTrait, QueryFilter,
    QueryOrder,
};

use crate::{models::_entities::registries, secrets::SecretKey};

/// Docker Hub, the registry of every image whose name has no host.
pub const DOCKER_HUB: &str = "docker.io";

/// What a pull sends to the registry.
#[derive(Clone, PartialEq, Eq)]
pub struct Login {
    pub host: String,
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for Login {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Login({}@{}, password: <redacted>)",
            self.username, self.host
        )
    }
}

impl Login {
    /// The address Docker expects in the auth header.
    #[must_use]
    pub fn server_address(&self) -> String {
        if self.host == DOCKER_HUB {
            "https://index.docker.io/v1/".into()
        } else {
            self.host.clone()
        }
    }
}

fn canonical(host: &str) -> String {
    match host {
        "index.docker.io" | "registry-1.docker.io" => DOCKER_HUB.into(),
        h => h.into(),
    }
}

/// The registry host an image reference pulls from.
#[must_use]
pub fn host_of(image: &str) -> String {
    match image.split_once('/') {
        Some((first, _)) if first.contains(['.', ':']) || first == "localhost" => canonical(first),
        _ => DOCKER_HUB.into(),
    }
}

/// A host typed by a person (`https://ghcr.io/`, ` GHCR.io `), reduced to
/// the registry name, or `None` when it is not one.
#[must_use]
pub fn normalize_host(input: &str) -> Option<String> {
    let h = input.trim().to_ascii_lowercase();
    let h = h
        .strip_prefix("https://")
        .or_else(|| h.strip_prefix("http://"))
        .unwrap_or(&h)
        .trim_end_matches('/');
    let valid = !h.is_empty()
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'));
    valid.then(|| canonical(h))
}

/// Save the login for `host`, replacing the one it had.
///
/// # Errors
/// Database failure.
pub async fn save(
    db: &DatabaseConnection,
    key: &SecretKey,
    host: &str,
    username: &str,
    password: &str,
) -> Result<()> {
    let sealed = key.seal(password);
    match find(db, host).await? {
        Some(r) => {
            let mut a: registries::ActiveModel = r.into();
            a.username = Set(username.into());
            a.password_sealed = Set(sealed);
            a.update(db).await?;
        }
        None => {
            registries::ActiveModel {
                host: Set(host.into()),
                username: Set(username.into()),
                password_sealed: Set(sealed),
                ..Default::default()
            }
            .insert(db)
            .await?;
        }
    }
    Ok(())
}

async fn find(db: &DatabaseConnection, host: &str) -> Result<Option<registries::Model>> {
    Ok(registries::Entity::find()
        .filter(registries::Column::Host.eq(host))
        .one(db)
        .await?)
}

/// # Errors
/// Database failure.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<registries::Model>> {
    Ok(registries::Entity::find()
        .order_by_asc(registries::Column::Host)
        .all(db)
        .await?)
}

/// # Errors
/// Database failure.
pub async fn delete(db: &DatabaseConnection, id: i64) -> Result<()> {
    registries::Entity::delete_by_id(id).exec(db).await?;
    Ok(())
}

/// The login for the registry `image` pulls from, if one is saved.
///
/// # Errors
/// Database failure, or a password the panel key cannot open.
pub async fn login_for(
    db: &DatabaseConnection,
    key: &SecretKey,
    image: &str,
) -> Result<Option<Login>> {
    let Some(r) = find(db, &host_of(image)).await? else {
        return Ok(None);
    };
    let password = key
        .open(&r.password_sealed)
        .map_err(|e| Error::string(&format!("registry login for {}: {e}", r.host)))?;
    Ok(Some(Login {
        host: r.host,
        username: r.username,
        password,
    }))
}
