//! Settings > Servers: machines Apps can run on, reached over SSH with a
//! key the panel makes.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{
    deploy::Deps,
    models::servers::{self, NewServer},
    views::Views,
};

async fn page(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let deps = Deps::from_ctx(ctx)?;
    let known_hosts = deps.settings.data_dir.join("known_hosts");
    let mut rows = Vec::new();
    for s in servers::all(&ctx.db).await? {
        rows.push(serde_json::json!({
            "id": s.id, "name": s.name, "host": s.host, "port": s.port, "user": s.user,
            "public_key": s.ssh_key_pub, "status": s.status, "last_error": s.last_error,
            "swarm": s.swarm, "base_domain": s.base_domain,
            "checked": s.checked_at.map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string()),
            "host_key": crate::servers::host_key(&known_hosts, &s).await,
            "apps": servers::users_of(&ctx.db, s.id).await?,
        }));
    }
    let html = format::render().view(
        v,
        "settings/servers.html",
        data!({
            "section": "servers", "servers": rows, "notice": notice,
            "panel_base": crate::proxy::base_domain(&deps.settings, None),
        }),
    )?;
    Ok((status, html).into_response())
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, None, StatusCode::OK).await
}

const NEW: &str = "settings/server_new.html";

/// The add-a-server form, opened in the drawer from the Servers page.
async fn new(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    let form = serde_json::json!({"name": "", "host": "", "port": "22", "user": "root"});
    super::settings::form_page(&v, NEW, "servers", form, None, StatusCode::OK)
}

#[derive(Deserialize)]
struct Add {
    #[serde(default)]
    name: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    port: String,
    #[serde(default)]
    user: String,
}

async fn add(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<Add>,
) -> Result<Response> {
    // The form comes back with what was typed.
    let back = |msg: &str| {
        let form =
            serde_json::json!({"name": f.name, "host": f.host, "port": f.port, "user": f.user});
        super::settings::form_page(
            &v,
            NEW,
            "servers",
            form,
            Some(msg),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
    };
    let new = NewServer {
        name: f.name.trim().to_string(),
        host: f.host.trim().to_string(),
        port: match f.port.trim() {
            "" => 22,
            p => p.parse().unwrap_or(0),
        },
        user: match f.user.trim() {
            "" => "root".to_string(),
            u => u.to_string(),
        },
    };
    if let Err(e) = new.validate() {
        return back(e.0);
    }
    let deps = Deps::from_ctx(&ctx)?;
    if let Some(why) = servers::host_refused(&ctx.db, &deps.settings, &new.host).await? {
        return page(&ctx, &v, Some(&why), StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    let (private, public) = deps
        .builder
        .keygen(&format!("roolify-{}", new.name))
        .await?;
    if servers::create(&ctx.db, &deps.key, &new, &private, &public)
        .await
        .is_err()
    {
        return back("A server with that name already exists.");
    }
    format::redirect("/settings/servers")
}

async fn find(ctx: &AppContext, id: i64) -> Result<servers::Model> {
    servers::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .ok_or(Error::NotFound)
}

const DOMAIN: &str = "settings/server_domain.html";

/// The base-domain form of server `id`, opened in the drawer.
async fn domain_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let s = find(&ctx, id).await?;
    let form = serde_json::json!({"id": s.id, "name": s.name, "base_domain": s.base_domain});
    super::settings::form_page(&v, DOMAIN, "servers", form, None, StatusCode::OK)
}

#[derive(Deserialize)]
struct BaseDomain {
    #[serde(default)]
    base_domain: String,
}

/// Set or clear a server's base domain; its Caddy takes it now.
async fn set_domain(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
    Form(f): Form<BaseDomain>,
) -> Result<Response> {
    let s = find(&ctx, id).await?;
    let deps = Deps::from_ctx(&ctx)?;
    let base = f
        .base_domain
        .trim()
        .trim_start_matches("*.")
        .to_ascii_lowercase();
    let base = (!base.is_empty()).then_some(base);
    if let Some(b) = &base {
        if let Some(why) =
            crate::routing::base_refused(&ctx.db, &deps.settings, b, Some(id)).await?
        {
            let form = serde_json::json!({"id": s.id, "name": s.name, "base_domain": b});
            return super::settings::form_page(
                &v,
                DOMAIN,
                "servers",
                form,
                Some(&why),
                StatusCode::UNPROCESSABLE_ENTITY,
            );
        }
    }
    let mut row: servers::ActiveModel = s.into();
    row.base_domain = Set(base);
    let s = row.update(&ctx.db).await?;
    // Saved even when the server is out of reach: its next sync takes it.
    let synced = match deps.on(Some(s.clone())).await {
        Ok(d) => d.sync_proxy(&ctx.db).await,
        Err(e) => Err(e),
    };
    match synced {
        Ok(()) => format::redirect("/settings/servers"),
        Err(e) => {
            let msg = format!(
                "Saved. The Caddy on {} has not taken it yet: {e}. It does on the next deploy there.",
                s.name
            );
            page(&ctx, &v, Some(&msg), StatusCode::OK).await
        }
    }
}

/// Connect, check Docker, start the network and Caddy, record the outcome.
async fn check(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    let s = find(&ctx, id).await?;
    let deps = Deps::from_ctx(&ctx)?;
    let outcome = crate::servers::check(&deps, &s)
        .await
        .map_err(|e| e.to_string());
    servers::record_check(&ctx.db, id, outcome).await?;
    format::redirect("/settings/servers")
}

async fn forget_host_key(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    let s = find(&ctx, id).await?;
    let deps = Deps::from_ctx(&ctx)?;
    let known_hosts = deps.settings.data_dir.join("known_hosts");
    crate::servers::forget_host_key(&deps, &known_hosts, &s).await?;
    format::redirect("/settings/servers")
}

async fn remove(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(id): Path<i64>,
) -> Result<Response> {
    let s = find(&ctx, id).await?;
    let users = servers::users_of(&ctx.db, id).await?;
    if !users.is_empty() {
        let msg = format!(
            "{} cannot be deleted: {} use it. Move or delete them first.",
            s.name,
            users.join(", ")
        );
        return page(&ctx, &v, Some(&msg), StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    // Its Caddy holds 80/443 for Coolify's proxy there: removing it would
    // leave every Coolify site down with nothing to Restore from.
    if crate::proxy::handoff::current(&ctx.db, Some(id))
        .await?
        .is_some()
    {
        let msg = format!(
            "{} cannot be deleted while Roolify holds its ports 80 and 443: restore its proxy first in Settings > Proxy.",
            s.name
        );
        return page(&ctx, &v, Some(&msg), StatusCode::UNPROCESSABLE_ENTITY).await;
    }
    let deps = Deps::from_ctx(&ctx)?;
    // Best effort: Roolify's Caddy and network leave the machine too. A
    // server that cannot be reached is deleted all the same.
    let teardown = async {
        let on = deps.on(Some(s.clone())).await?;
        on.engine.remove(crate::boot::CADDY_NAME).await?;
        on.engine.remove_network(crate::deploy::NETWORK).await
    };
    match tokio::time::timeout(std::time::Duration::from_secs(30), teardown).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(server = s.name, error = %e, "could not remove Caddy there"),
        Err(_) => tracing::warn!(server = s.name, "timed out removing Caddy there"),
    }
    deps.connector.forget(id).await;
    servers::Entity::delete_by_id(id).exec(&ctx.db).await?;
    // Its host key goes too, unless another server is the same address:
    // a new machine there later is trusted on first use again.
    let shared = servers::all(&ctx.db)
        .await?
        .iter()
        .any(|o| o.host == s.host && o.port == s.port);
    if !shared {
        let known_hosts = deps.settings.data_dir.join("known_hosts");
        if let Err(e) = crate::servers::forget_host_key(&deps, &known_hosts, &s).await {
            tracing::warn!(server = s.name, error = %e, "could not forget the host key");
        }
    }
    let _ = tokio::fs::remove_dir_all(deps.settings.data_dir.join("servers").join(id.to_string()))
        .await;
    let msg = format!(
        "Deleted {}. The panel's key is still in {}'s ~/.ssh/authorized_keys on {}: \
         remove the line ending in roolify-{} by hand.",
        s.name, s.user, s.host, s.name
    );
    page(&ctx, &v, Some(&msg), StatusCode::OK).await
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/servers", get(show))
        .add("/settings/servers", post(add))
        .add("/settings/servers/new", get(new))
        .add("/settings/servers/{id}/check", post(check))
        .add("/settings/servers/{id}/domain", get(domain_form))
        .add("/settings/servers/{id}/domain", post(set_domain))
        .add(
            "/settings/servers/{id}/forget-host-key",
            post(forget_host_key),
        )
        .add("/settings/servers/{id}/delete", post(remove))
}
