//! Settings > Proxy: hand ports 80/443 over from another platform's proxy
//! on this server, put it back, and move its domains to Roolify one by one.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{
    controllers::audit,
    deploy::Deps,
    proxy::{
        fallback::{self, ServedBy},
        handoff::{self, HandoffStatus},
    },
    views::Views,
};

async fn page(
    ctx: &AppContext,
    v: &Views,
    notice: Option<String>,
    status: StatusCode,
) -> Result<Response> {
    let deps = Deps::from_ctx(ctx)?;
    let engine = deps.engine.as_ref();
    let state = handoff::status_with(&ctx.db, engine).await?;
    let preview = if state == HandoffStatus::None {
        handoff::preview(engine).await?
    } else {
        None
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
    let plain = fallback::plain_http(&ctx.db).await?;
    let domains: Vec<_> = fallback::list(&ctx.db)
        .await?
        .into_iter()
        .map(|(d, by)| {
            let plain = plain.contains(&d);
            serde_json::json!({"domain": d, "by": by, "plain": plain})
        })
        .collect();
    let html = format::render().view(
        v,
        "settings/proxy.html",
        data!({
            "section": "proxy", "state": state, "fallback": fallback, "since": since,
            "why": why, "preview": preview, "domains": domains, "notice": notice,
        }),
    )?;
    Ok((status, html).into_response())
}

/// The page again with what went wrong, or back to it when all went well.
async fn done(ctx: &AppContext, v: &Views, r: Result<()>) -> Result<Response> {
    match r {
        Ok(()) => format::redirect("/settings/proxy"),
        Err(e) => {
            let why = match e {
                Error::BadRequest(m) => m,
                other => other.to_string(),
            };
            page(ctx, v, Some(why), StatusCode::UNPROCESSABLE_ENTITY).await
        }
    }
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, None, StatusCode::OK).await
}

async fn handoff_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let deps = Deps::from_ctx(&ctx)?;
    let preview = handoff::preview(deps.engine.as_ref()).await?;
    let count = fallback::domains(&ctx).await?.len();
    format::render().view(
        &v,
        "settings/proxy_handoff.html",
        data!({"preview": preview, "count": count}),
    )
}

async fn hand_off(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    audit::action("hand off ports 80/443");
    audit::target(handoff::FALLBACK);
    let r = handoff::hand_off(&Deps::from_ctx(&ctx)?).await;
    done(&ctx, &v, r).await
}

async fn restore(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    audit::action("restore the other proxy");
    audit::target(handoff::FALLBACK);
    let r = handoff::restore(&Deps::from_ctx(&ctx)?).await;
    done(&ctx, &v, r).await
}

#[derive(Deserialize)]
struct Add {
    domain: String,
    #[serde(default)]
    plain_http: Option<String>,
}

async fn add(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<Add>,
) -> Result<Response> {
    audit::action("list a domain on the other proxy");
    audit::target(f.domain.trim());
    let mut r = fallback::set_domain_served_by(&ctx, &f.domain, ServedBy::Fallback).await;
    if r.is_ok() && f.plain_http.is_some() {
        r = fallback::set_plain_http(&ctx, &f.domain, true).await;
    }
    done(&ctx, &v, r).await
}

async fn serve(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(domain): Path<String>,
) -> Result<Response> {
    audit::action("serve a domain from Roolify");
    let r = fallback::set_domain_served_by(&ctx, &domain, ServedBy::Roolify).await;
    done(&ctx, &v, r).await
}

async fn send_back(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(domain): Path<String>,
) -> Result<Response> {
    audit::action("send a domain back to the other proxy");
    let r = fallback::set_domain_served_by(&ctx, &domain, ServedBy::Fallback).await;
    done(&ctx, &v, r).await
}

async fn remove(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(domain): Path<String>,
) -> Result<Response> {
    audit::action("unlist a domain of the other proxy");
    let r = fallback::remove(&ctx, &domain).await;
    done(&ctx, &v, r).await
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
        .add("/settings/proxy/domains/{domain}/remove", post(remove))
}
