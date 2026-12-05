//! API tokens: `rlf_` plus 64 hex characters, stored as SHA-256 only.

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder,
};
use sha2::{Digest, Sha256};

pub use super::_entities::api_tokens::{ActiveModel, Column, Entity, Model};

/// The SHA-256 of a token, in hex: what the database keeps.
#[must_use]
pub fn hash(token: &str) -> String {
    Sha256::digest(token.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// What a token may be allowed, weakest first. The same names as members'
/// roles.
pub const ROLES: [&str; 3] = ["viewer", "developer", "admin"];

impl Model {
    /// The role the token acts with. Unknown values read as viewer, so a
    /// bad row never grants writes.
    #[must_use]
    pub fn effective_role(&self) -> &'static str {
        ROLES
            .into_iter()
            .find(|r| *r == self.role)
            .unwrap_or("viewer")
    }

    /// Whether the token may change anything: deploy, set variables or a
    /// domain. Viewer tokens only read.
    #[must_use]
    pub fn can_write(&self) -> bool {
        self.effective_role() != "viewer"
    }
}

/// A new token named `name`, owned by user `owner` and acting as `role`
/// (one of [`ROLES`]); the clear token is returned this once.
///
/// # Errors
/// Database failure.
pub async fn issue(
    db: &DatabaseConnection,
    name: &str,
    role: &str,
    owner: i64,
) -> Result<(Model, String), DbErr> {
    let token = format!(
        "rlf_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let row = ActiveModel {
        name: Set(name.to_string()),
        token_hash: Set(hash(&token)),
        role: Set(role.to_string()),
        user_id: Set(Some(owner)),
        ..Default::default()
    }
    .insert(db)
    .await?;
    Ok((row, token))
}

/// The token's row, with its last use recorded, or `None` when unknown.
///
/// # Errors
/// Database failure.
pub async fn authenticate(db: &DatabaseConnection, token: &str) -> Result<Option<Model>, DbErr> {
    let Some(row) = Entity::find()
        .filter(Column::TokenHash.eq(hash(token)))
        .one(db)
        .await?
    else {
        return Ok(None);
    };
    let mut a: ActiveModel = row.into();
    a.last_used_at = Set(Some(chrono::Utc::now().into()));
    Ok(Some(a.update(db).await?))
}

/// # Errors
/// Database failure.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<Model>, DbErr> {
    Entity::find().order_by_asc(Column::Id).all(db).await
}
