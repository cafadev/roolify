//! Domains the other platform's proxy still answers after the handoff,
//! and which of them Roolify serves instead (cut over), one at a time.

use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder,
};

use crate::{deploy::Deps, models::_entities::fallback_domains};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ServedBy {
    Roolify,
    Fallback,
}

impl ServedBy {
    fn as_str(self) -> &'static str {
        match self {
            Self::Roolify => "roolify",
            Self::Fallback => "fallback",
        }
    }
}

/// Every listed domain with who serves it, by name.
///
/// # Errors
/// Database failure.
pub async fn list<C: ConnectionTrait>(db: &C) -> Result<Vec<(String, ServedBy)>> {
    Ok(fallback_domains::Entity::find()
        .order_by_asc(fallback_domains::Column::Domain)
        .all(db)
        .await?
        .into_iter()
        .map(|d| {
            let by = if d.served_by == "roolify" {
                ServedBy::Roolify
            } else {
                ServedBy::Fallback
            };
            (d.domain, by)
        })
        .collect())
}

/// The listed domains Coolify serves on plain HTTP only.
///
/// # Errors
/// Database failure.
pub async fn plain_http<C: ConnectionTrait>(db: &C) -> Result<Vec<String>> {
    Ok(fallback_domains::Entity::find()
        .filter(fallback_domains::Column::PlainHttp.eq(true))
        .all(db)
        .await?
        .into_iter()
        .map(|d| d.domain)
        .collect())
}

/// Mark a listed `domain` as served by the other proxy on plain HTTP only
/// (or not), then reload Caddy.
///
/// # Errors
/// Database or Caddy failure.
pub async fn set_plain_http(ctx: &AppContext, domain: &str, plain: bool) -> Result<()> {
    fallback_domains::Entity::update_many()
        .col_expr(
            fallback_domains::Column::PlainHttp,
            sea_orm::sea_query::Expr::value(plain),
        )
        .filter(fallback_domains::Column::Domain.eq(domain.trim().to_ascii_lowercase()))
        .exec(&ctx.db)
        .await?;
    Deps::from_ctx(ctx)?.sync_proxy(&ctx.db).await
}

/// The domains the other proxy still serves.
///
/// # Errors
/// Database failure.
pub async fn domains(ctx: &AppContext) -> Result<Vec<String>> {
    Ok(list(&ctx.db)
        .await?
        .into_iter()
        .filter(|(_, by)| *by == ServedBy::Fallback)
        .map(|(d, _)| d)
        .collect())
}

/// List `domain` (when new) as served by `by`, then reload Caddy. Roolify
/// serves it only once one of its deployed Apps answers on it.
///
/// # Errors
/// `BadRequest` for a malformed domain or one no Roolify App answers on;
/// database or Caddy failure.
pub async fn set_domain_served_by(ctx: &AppContext, domain: &str, by: ServedBy) -> Result<()> {
    let deps = Deps::from_ctx(ctx)?;
    let domain = domain.trim().to_ascii_lowercase();
    crate::models::apps::validate_domain(&domain)
        .map_err(|e| Error::BadRequest(e.0.to_string()))?;
    if by == ServedBy::Roolify
        && !crate::proxy::own_sites(&ctx.db, &deps.settings)
            .await?
            .iter()
            .any(|s| s.host == domain)
    {
        return Err(Error::BadRequest(format!(
            "No App deployed in Roolify answers on {domain} yet: add the domain to it and deploy first."
        )));
    }
    match fallback_domains::Entity::find()
        .filter(fallback_domains::Column::Domain.eq(&domain))
        .one(&ctx.db)
        .await?
    {
        Some(d) => {
            let mut d: fallback_domains::ActiveModel = d.into();
            d.served_by = Set(by.as_str().into());
            d.update(&ctx.db).await?;
        }
        None => {
            fallback_domains::ActiveModel {
                domain: Set(domain),
                served_by: Set(by.as_str().into()),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await?;
        }
    }
    deps.sync_proxy(&ctx.db).await
}

/// Take `domain` off the list; Caddy stops forwarding it.
///
/// # Errors
/// Database or Caddy failure.
pub async fn remove(ctx: &AppContext, domain: &str) -> Result<()> {
    fallback_domains::Entity::delete_many()
        .filter(fallback_domains::Column::Domain.eq(domain.trim().to_ascii_lowercase()))
        .exec(&ctx.db)
        .await?;
    Deps::from_ctx(ctx)?.sync_proxy(&ctx.db).await
}
