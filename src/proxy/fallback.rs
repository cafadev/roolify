//! Domains the other platform's proxy still answers after the handoff,
//! and which of them Roolify serves instead (cut over), one at a time. Each
//! domain belongs to one server's Caddy (`server_id`, `None`: the panel host).

use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter,
    QueryOrder,
};

use crate::{models::_entities::fallback_domains, proxy::handoff::deps_for};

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

fn on(server: Option<i64>) -> sea_orm::Condition {
    let col = fallback_domains::Column::ServerId;
    sea_orm::Condition::all().add(server.map_or_else(|| col.is_null(), |id| col.eq(id)))
}

fn clean(domain: &str) -> String {
    domain.trim().to_ascii_lowercase()
}

/// Every domain listed on `server` with who serves it, by name.
///
/// # Errors
/// Database failure.
pub async fn list<C: ConnectionTrait>(
    db: &C,
    server: Option<i64>,
) -> Result<Vec<(String, ServedBy)>> {
    Ok(fallback_domains::Entity::find()
        .filter(on(server))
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

/// The domains listed on `server` that Coolify serves on plain HTTP only.
///
/// # Errors
/// Database failure.
pub async fn plain_http<C: ConnectionTrait>(db: &C, server: Option<i64>) -> Result<Vec<String>> {
    Ok(fallback_domains::Entity::find()
        .filter(on(server))
        .filter(fallback_domains::Column::PlainHttp.eq(true))
        .all(db)
        .await?
        .into_iter()
        .map(|d| d.domain)
        .collect())
}

/// The listed row of `domain`, whatever its server.
///
/// # Errors
/// Database failure.
pub async fn find<C: ConnectionTrait>(
    db: &C,
    domain: &str,
) -> Result<Option<fallback_domains::Model>> {
    Ok(fallback_domains::Entity::find()
        .filter(fallback_domains::Column::Domain.eq(clean(domain)))
        .one(db)
        .await?)
}

/// Reload the Caddy of `server`.
async fn sync(ctx: &AppContext, server: Option<i64>) -> Result<()> {
    deps_for(ctx, server).await?.sync_proxy(&ctx.db).await
}

/// Mark a listed `domain` as served by the other proxy on plain HTTP only
/// (or not), then reload its server's Caddy.
///
/// # Errors
/// Database or Caddy failure.
pub async fn set_plain_http(ctx: &AppContext, domain: &str, plain: bool) -> Result<()> {
    let Some(row) = find(&ctx.db, domain).await? else {
        return Ok(());
    };
    let server = row.server_id;
    let mut row: fallback_domains::ActiveModel = row.into();
    row.plain_http = Set(plain);
    row.update(&ctx.db).await?;
    sync(ctx, server).await
}

/// The domains the other proxy on `server` still serves.
///
/// # Errors
/// Database failure.
pub async fn domains(ctx: &AppContext, server: Option<i64>) -> Result<Vec<String>> {
    Ok(list(&ctx.db, server)
        .await?
        .into_iter()
        .filter(|(_, by)| *by == ServedBy::Fallback)
        .map(|(d, _)| d)
        .collect())
}

/// List `domain` on `server` (when new; a listed one keeps its server) as
/// served by `by`, then reload that server's Caddy. Roolify serves it only
/// once one of its deployed Apps on that server answers on it.
///
/// # Errors
/// `BadRequest` for a malformed domain or one no Roolify App answers on;
/// database or Caddy failure.
pub async fn set_domain_served_by(
    ctx: &AppContext,
    server: Option<i64>,
    domain: &str,
    by: ServedBy,
) -> Result<()> {
    let domain = clean(domain);
    crate::models::apps::validate_domain(&domain)
        .map_err(|e| Error::BadRequest(e.0.to_string()))?;
    let row = find(&ctx.db, &domain).await?;
    let server = row.as_ref().map_or(server, |r| r.server_id);
    let deps = deps_for(ctx, server).await?;
    if by == ServedBy::Roolify
        && !crate::proxy::own_sites(&ctx.db, &deps.settings, deps.server.as_ref())
            .await?
            .iter()
            .any(|s| s.host == domain)
    {
        return Err(Error::BadRequest(format!(
            "No App deployed in Roolify answers on {domain} yet: add the domain to it and deploy first."
        )));
    }
    match row {
        Some(d) => {
            let mut d: fallback_domains::ActiveModel = d.into();
            d.served_by = Set(by.as_str().into());
            d.update(&ctx.db).await?;
        }
        None => {
            fallback_domains::ActiveModel {
                domain: Set(domain),
                served_by: Set(by.as_str().into()),
                server_id: Set(server),
                ..Default::default()
            }
            .insert(&ctx.db)
            .await?;
        }
    }
    deps.sync_proxy(&ctx.db).await
}

/// Take `domain` off the list; its server's Caddy stops forwarding it.
///
/// # Errors
/// Database or Caddy failure.
pub async fn remove(ctx: &AppContext, domain: &str) -> Result<()> {
    let Some(row) = find(&ctx.db, domain).await? else {
        return Ok(());
    };
    let server = row.server_id;
    fallback_domains::Entity::delete_by_id(row.id)
        .exec(&ctx.db)
        .await?;
    sync(ctx, server).await
}
