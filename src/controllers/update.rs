//! Settings > Update: the channel and automatic updates, the newest release
//! on the channel with what changed since this one, the pre-flight checks,
//! and the install.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{
    secrets::SecretKey,
    settings::Settings,
    update::{self, Channel, Paths, Policy},
    views::Views,
};

const CURRENT: &str = env!("CARGO_PKG_VERSION");

fn settings(ctx: &AppContext) -> Result<Settings> {
    ctx.shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))
}

fn key(ctx: &AppContext) -> Result<SecretKey> {
    ctx.shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("panel key missing"))
}

async fn page(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    updating: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let s = settings(ctx)?;
    let policy = update::policy(&ctx.db, &key(ctx)?).await?;
    let (mut available, mut notes, mut error, mut checks) = (None, Vec::new(), None, Vec::new());
    if updating.is_none() {
        match update::check(&s.releases_api, policy.channel, CURRENT).await {
            Ok(Some(a)) => {
                let paths = Paths::current(&s.data_dir)?;
                checks = update::preflight(&ctx.db, &paths, update::under_service()).await?;
                available = Some(a.tag);
                notes = a.notes;
            }
            Ok(None) => {}
            Err(e) => error = Some(e.to_string()),
        }
    }
    let ready = checks.iter().all(|c| c.ok);
    // Running an older version than the last one installed: it rolled back.
    let rolled_back = policy.tried.filter(|t| update::newer(t, CURRENT));
    let html = format::render().view(
        v,
        "settings/update.html",
        data!({
            "section": "update", "current": CURRENT, "available": available,
            "notes": notes, "checks": checks, "ready": ready,
            "channel": policy.channel, "auto": policy.auto, "rolled_back": rolled_back,
            "error": error, "notice": notice, "updating": updating,
        }),
    )?;
    Ok((status, html).into_response())
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, None, None, StatusCode::OK).await
}

async fn apply(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let refuse = |msg: String| {
        let (ctx, v) = (ctx.clone(), v.clone());
        async move { page(&ctx, &v, Some(&msg), None, StatusCode::UNPROCESSABLE_ENTITY).await }
    };
    let s = settings(&ctx)?;
    let key = key(&ctx)?;
    let channel = update::policy(&ctx.db, &key).await?.channel;
    let available = match update::check(&s.releases_api, channel, CURRENT).await {
        Ok(Some(a)) => a,
        Ok(None) => return refuse("This is already the latest version.".into()).await,
        Err(e) => return refuse(e.to_string()).await,
    };
    let paths = Paths::current(&s.data_dir)?;
    // The page showed the checks; they may have changed since.
    let checks = update::preflight(&ctx.db, &paths, update::under_service()).await?;
    if let Some(why) = update::blocker(&checks) {
        return refuse(why).await;
    }
    if let Err(e) = update::install(
        &ctx.db,
        &key,
        update::PUBLIC_KEY,
        &available,
        &paths,
        CURRENT,
    )
    .await
    {
        return refuse(format!(
            "The update stopped before changing anything it could not undo: {e}"
        ))
        .await;
    }
    tracing::info!(tag = %available.tag, "updated; restarting");
    update::restart_soon();
    page(&ctx, &v, None, Some(&available.tag), StatusCode::OK).await
}

const POLICY_FORM: &str = "settings/update_policy.html";

async fn policy_page(
    v: &Views,
    p: &Policy,
    notice: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let html = format::render().view(
        v,
        POLICY_FORM,
        data!({"section": "update", "channel": p.channel, "auto": p.auto, "notice": notice}),
    )?;
    Ok((status, html).into_response())
}

async fn edit_policy(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let p = update::policy(&ctx.db, &key(&ctx)?).await?;
    policy_page(&v, &p, None, StatusCode::OK).await
}

#[derive(Debug, Deserialize)]
struct PolicyForm {
    channel: String,
    auto: Option<String>,
}

async fn save_policy(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<PolicyForm>,
) -> Result<Response> {
    let key = key(&ctx)?;
    let mut p = update::policy(&ctx.db, &key).await?;
    let Some(channel) = Channel::parse(&f.channel) else {
        return policy_page(
            &v,
            &p,
            Some("Pick the stable or the edge channel."),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    };
    p.channel = channel;
    p.auto = f.auto.is_some();
    update::save_policy(&ctx.db, &key, &p).await?;
    format::redirect("/settings/update")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings/update", get(show))
        .add("/settings/update", post(apply))
        .add("/settings/update/policy", get(edit_policy))
        .add("/settings/update/policy", post(save_policy))
}
