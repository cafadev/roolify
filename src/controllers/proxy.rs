//! Settings > Proxy: hand ports 80/443 over from another platform's proxy
//! on the panel host or a managed server (`?server=<id>`), put it back, and
//! move its domains to Roolify one by one.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{
    controllers::audit,
    models::servers,
    proxy::{
        fallback::{self, ServedBy},
        handoff::{self, HandoffStatus},
    },
    views::Views,
};

/// The server a page or form is about: `server=<id>`, else the panel host.
#[derive(Deserialize, Default)]
struct On {
    #[serde(default)]
    server: String,
}

impl On {
    fn id(&self) -> Option<i64> {
        self.server.trim().parse().ok()
    }
}

/// `?server=<id>`, or nothing for the panel host.
fn query(server: Option<i64>) -> String {
    server.map(|id| format!("?server={id}")).unwrap_or_default()
}

async fn page(
    ctx: &AppContext,
    v: &Views,
    server: Option<i64>,
    notice: Option<String>,
    status: StatusCode,
) -> Result<Response> {
    let all = servers::all(&ctx.db).await?;
    let name = match server {
        Some(id) => Some(
            all.iter()
                .find(|s| s.id == id)
                .ok_or(Error::NotFound)?
                .name
                .clone(),
        ),
        None => None,
    };
    let progress = handoff::progress(server);
    let notice = notice.or_else(|| progress.as_ref().and_then(|p| p.failed.clone()));
    let running = progress.filter(|p| p.running);
    // A server that cannot be reached shows why instead of failing the page.
    let (state, preview) = match handoff::deps_for(ctx, server).await {
        Ok(deps) => {
            let engine = deps.engine.as_ref();
            let state = handoff::status_with(&ctx.db, engine, server).await?;
            let preview = if state == HandoffStatus::None {
                handoff::preview(engine).await?
            } else {
                None
            };
            (state, preview)
        }
        Err(e) => (
            HandoffStatus::Broken {
                why: format!("Roolify could not reach this server's Docker: {e}"),
            },
            None,
        ),
    };
    let (state, fallback, since, why) = match state {
        HandoffStatus::None => ("none", None, None, None),
        HandoffStatus::Active { fallback, since } => (
            "active",
            Some(fallback),
            Some(since.format("%Y-%m-%d %H:%M UTC").to_string()),
            None,
        ),
        HandoffStatus::Broken { why } => ("broken", None, None, Some(why)),
    };
    let plain = fallback::plain_http(&ctx.db, server).await?;
    let domains: Vec<_> = fallback::list(&ctx.db, server)
        .await?
        .into_iter()
        .map(|(d, by)| {
            let plain = plain.contains(&d);
            serde_json::json!({"domain": d, "by": by, "plain": plain})
        })
        .collect();
    let servers: Vec<_> = all
        .iter()
        .map(|s| serde_json::json!({"id": s.id, "name": s.name}))
        .collect();
    let html = format::render().view(
        v,
        "settings/proxy.html",
        data!({
            "section": "proxy", "state": state, "fallback": fallback, "since": since,
            "why": why, "preview": preview, "domains": domains, "notice": notice,
            "running": running, "servers": servers, "server": server, "server_name": name,
            "q": query(server),
        }),
    )?;
    Ok((status, html).into_response())
}

/// The page again with what went wrong, or back to it when all went well.
async fn done(ctx: &AppContext, v: &Views, server: Option<i64>, r: Result<()>) -> Result<Response> {
    match r {
        Ok(()) => format::redirect(&format!("/settings/proxy{}", query(server))),
        Err(e) => {
            let why = match e {
                Error::BadRequest(m) => m,
                other => other.to_string(),
            };
            page(ctx, v, server, Some(why), StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Query(on): Query<On>,
) -> Result<Response> {
    page(&ctx, &v, on.id(), None, StatusCode::OK).await
}

async fn handoff_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Query(on): Query<On>,
) -> Result<Response> {
    let server = on.id();
    let deps = handoff::deps_for(&ctx, server).await?;
    let preview = handoff::preview(deps.engine.as_ref()).await?;
    let count = fallback::domains(&ctx, server).await?.len();
    let resume = handoff::current(&ctx.db, server).await?.is_some();
    format::render().view(
        &v,
        "settings/proxy_handoff.html",
        data!({
            "preview": preview, "count": count, "resume": resume,
            "server": server, "q": query(server),
            "server_name": deps.server.as_ref().map(|s| s.name.clone()),
        }),
    )
}

async fn hand_off(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(on): Form<On>,
) -> Result<Response> {
    audit::action("hand off ports 80/443");
    audit::target(handoff::FALLBACK);
    let server = on.id();
    let r = match handoff::deps_for(&ctx, server).await {
        Ok(deps) => handoff::hand_off(&deps).await,
        Err(e) => Err(e),
    };
    done(&ctx, &v, server, r).await
}

async fn restore(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(on): Form<On>,
) -> Result<Response> {
    audit::action("restore the other proxy");
    audit::target(handoff::FALLBACK);
    let server = on.id();
    let r = match handoff::deps_for(&ctx, server).await {
        Ok(deps) => handoff::restore(&deps).await,
        Err(e) => Err(e),
    };
    done(&ctx, &v, server, r).await
}

#[derive(Deserialize)]
struct Add {
    domain: String,
    #[serde(default)]
    plain_http: Option<String>,
    #[serde(default)]
    server: String,
}

async fn add(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<Add>,
) -> Result<Response> {
    audit::action("list a domain on the other proxy");
    audit::target(f.domain.trim());
    let server = On { server: f.server }.id();
    let mut r = fallback::set_domain_served_by(&ctx, server, &f.domain, ServedBy::Fallback).await;
    if r.is_ok() && f.plain_http.is_some() {
        r = fallback::set_plain_http(&ctx, &f.domain, true).await;
    }
    done(&ctx, &v, server, r).await
}

/// Where a serve or send-back form came from, to go back to, and the
/// server whose Caddy lists a domain not listed yet.
#[derive(Deserialize, Default)]
struct Back {
    #[serde(default)]
    back: String,
    #[serde(default)]
    server: String,
}

/// The server a listed `domain` belongs to, else the form's.
async fn server_of(ctx: &AppContext, domain: &str, form: &str) -> Result<Option<i64>> {
    Ok(match fallback::find(&ctx.db, domain).await? {
        Some(row) => row.server_id,
        None => On {
            server: form.into(),
        }
        .id(),
    })
}

/// The App whose Migration page `back` is: only `/apps/<slug>/migration`,
/// so the redirect never leaves the panel.
fn migration_of(back: &str) -> Option<&str> {
    let slug = back.strip_prefix("/apps/")?.strip_suffix("/migration")?;
    let ok = !slug.is_empty()
        && slug
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-');
    ok.then_some(slug)
}

/// Like [`done`], but back on the App's Migration page when the form came
/// from there, with a refusal shown on it.
async fn moved(
    ctx: &AppContext,
    v: &Views,
    server: Option<i64>,
    r: Result<()>,
    back: &str,
) -> Result<Response> {
    let Some(slug) = migration_of(back) else {
        return done(ctx, v, server, r).await;
    };
    match r {
        Ok(()) => format::redirect(&format!("/apps/{slug}/migration")),
        Err(Error::BadRequest(why)) => {
            super::import::migration_view(
                ctx,
                v,
                slug,
                Some(&why),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(e) => done(ctx, v, server, Err(e)).await,
    }
}

async fn serve(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(domain): Path<String>,
    Form(b): Form<Back>,
) -> Result<Response> {
    audit::action("serve a domain from Roolify");
    let server = server_of(&ctx, &domain, &b.server).await?;
    let r = fallback::set_domain_served_by(&ctx, server, &domain, ServedBy::Roolify).await;
    moved(&ctx, &v, server, r, &b.back).await
}

async fn send_back(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(domain): Path<String>,
    Form(b): Form<Back>,
) -> Result<Response> {
    audit::action("send a domain back to the other proxy");
    let server = server_of(&ctx, &domain, &b.server).await?;
    let r = fallback::set_domain_served_by(&ctx, server, &domain, ServedBy::Fallback).await;
    moved(&ctx, &v, server, r, &b.back).await
}

async fn remove(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(domain): Path<String>,
) -> Result<Response> {
    audit::action("unlist a domain of the other proxy");
    let server = server_of(&ctx, &domain, "").await?;
    let r = fallback::remove(&ctx, &domain).await;
    done(&ctx, &v, server, r).await
}

#[derive(Deserialize)]
struct Plain {
    #[serde(default)]
    plain_http: Option<String>,
}

async fn plain(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(domain): Path<String>,
    Form(f): Form<Plain>,
) -> Result<Response> {
    audit::action("set a listed domain's plain HTTP");
    audit::target(domain.trim());
    let server = server_of(&ctx, &domain, "").await?;
    let r = fallback::set_plain_http(&ctx, &domain, f.plain_http.is_some()).await;
    done(&ctx, &v, server, r).await
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/proxy", get(show))
        .add("/settings/proxy/handoff", get(handoff_form))
        .add("/settings/proxy/handoff", post(hand_off))
        .add("/settings/proxy/handoff/restore", post(restore))
        .add("/settings/proxy/domains", post(add))
        .add("/settings/proxy/domains/{domain}/serve", post(serve))
        .add("/settings/proxy/domains/{domain}/fallback", post(send_back))
        .add("/settings/proxy/domains/{domain}/plain", post(plain))
        .add("/settings/proxy/domains/{domain}/remove", post(remove))
}
