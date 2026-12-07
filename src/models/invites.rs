//! Invites: an admin names an email and a role; the link sets the person's
//! password. The link holds `inv_` plus 64 hex characters, stored as SHA-256
//! only, and works once within 7 days.

use chrono::{Duration, Utc};
use loco_rs::model::ModelError;
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, DatabaseConnection, DbErr, EntityTrait,
    QueryFilter, QueryOrder, TransactionTrait,
};

pub use super::_entities::invites::{ActiveModel, Column, Entity, Model};
use super::{
    api_tokens::hash,
    users::{self, RegisterParams, Role},
};

pub const VALID_DAYS: i64 = 7;

/// A new invite for `email`, replacing any earlier one for it; the clear
/// token is returned this once, with whether a pending invite was replaced.
///
/// # Errors
/// Database failure.
pub async fn create(
    db: &DatabaseConnection,
    email: &str,
    role: Role,
) -> Result<(Model, String, bool), DbErr> {
    create_scoped(db, email, role, None).await
}

/// [`create`], for a member who reaches only `projects` (a stored
/// `crate::scope::Access`; `None` is every project).
///
/// # Errors
/// Database failure.
pub async fn create_scoped(
    db: &DatabaseConnection,
    email: &str,
    role: Role,
    projects: Option<String>,
) -> Result<(Model, String, bool), DbErr> {
    let token = format!(
        "inv_{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let txn = db.begin().await?;
    let replaced = Entity::delete_many()
        .filter(Column::Email.eq(email))
        .filter(Column::ExpiresAt.gt(Utc::now()))
        .exec(&txn)
        .await?
        .rows_affected
        > 0;
    Entity::delete_many()
        .filter(Column::Email.eq(email))
        .exec(&txn)
        .await?;
    let row = ActiveModel {
        email: Set(email.to_string()),
        role: Set(role.as_str().to_string()),
        projects: Set(projects),
        token_hash: Set(hash(&token)),
        expires_at: Set((Utc::now() + Duration::days(VALID_DAYS)).into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    txn.commit().await?;
    Ok((row, token, replaced))
}

/// Invites whose link still works, oldest first. Expired ones are deleted.
///
/// # Errors
/// Database failure.
pub async fn pending(db: &DatabaseConnection) -> Result<Vec<Model>, DbErr> {
    Entity::delete_many()
        .filter(Column::ExpiresAt.lte(Utc::now()))
        .exec(db)
        .await?;
    Entity::find()
        .filter(Column::ExpiresAt.gt(Utc::now()))
        .order_by_asc(Column::Id)
        .all(db)
        .await
}

/// The invite behind `token` when its link still works.
///
/// # Errors
/// Database failure.
pub async fn find_valid<C: sea_orm::ConnectionTrait>(
    db: &C,
    token: &str,
) -> Result<Option<Model>, DbErr> {
    Ok(Entity::find()
        .filter(Column::TokenHash.eq(hash(token)))
        .one(db)
        .await?
        .filter(|i| i.expires_at > Utc::now()))
}

/// Turns the invite into a member with the invite's role and spends it.
/// `Ok(None)` when the link is expired, used, or the email is already taken.
///
/// # Errors
/// Database failure, or a name the user model refuses.
pub async fn accept(
    db: &DatabaseConnection,
    token: &str,
    name: &str,
    password: &str,
) -> Result<Option<users::Model>, ModelError> {
    let txn = db.begin().await?;
    let Some(invite) = find_valid(&txn, token).await? else {
        return Ok(None);
    };
    redeem(txn, invite, name, password).await
}

/// Like [`accept`], for the pending invite to `email`: a sign-in provider
/// vouched for the address, as the link would have.
///
/// # Errors
/// Database failure, or a name the user model refuses.
pub async fn accept_for_email(
    db: &DatabaseConnection,
    email: &str,
    name: &str,
    password: &str,
) -> Result<Option<users::Model>, ModelError> {
    let txn = db.begin().await?;
    let Some(invite) = Entity::find()
        .filter(Column::Email.eq(email.trim().to_lowercase()))
        .filter(Column::ExpiresAt.gt(Utc::now()))
        .one(&txn)
        .await?
    else {
        return Ok(None);
    };
    redeem(txn, invite, name, password).await
}

async fn redeem(
    txn: sea_orm::DatabaseTransaction,
    invite: Model,
    name: &str,
    password: &str,
) -> Result<Option<users::Model>, ModelError> {
    let params = RegisterParams {
        email: invite.email.clone(),
        password: password.to_string(),
        name: name.to_string(),
    };
    let role = Role::parse(&invite.role).unwrap_or(Role::Viewer);
    let user = match users::Model::create_member(&txn, &params, role).await {
        Ok(u) => u,
        Err(ModelError::EntityAlreadyExists) => return Ok(None),
        Err(e) => return Err(e),
    };
    // The member reaches the projects the invite named.
    let user = if invite.projects.is_some() {
        let mut a: super::_entities::users::ActiveModel = user.into();
        a.projects = sea_orm::ActiveValue::Set(invite.projects.clone());
        a.update(&txn).await?
    } else {
        user
    };
    Entity::delete_by_id(invite.id).exec(&txn).await?;
    txn.commit().await?;
    Ok(Some(user))
}
