//! Settings: the server values, which an admin edits here in place of the
//! environment's, and the backup bucket.

use loco_rs::prelude::*;

use crate::views::Views;

use crate::{
    secrets::SecretKey,
    settings::{Overrides, OverridesForm, Settings},
};

const NOT_SET: &str = "Not set";
const GENERAL: &str = "settings/show.html";
const BACKUPS: &str = "settings/backups.html";

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    page(&ctx, &v, GENERAL, None, axum::http::StatusCode::OK).await
}

/// The Backups page: where backups go, their schedule and restore drill.
async fn backups(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    page(&ctx, &v, BACKUPS, None, axum::http::StatusCode::OK).await
}

/// A settings form on a page of its own (`settings/_form.html`), which its
/// settings page opens in the drawer. `data` carries what the form shows;
/// `notice` says why it came back.
///
/// # Errors
/// Template failure.
pub fn form_page(
    v: &Views,
    view: &str,
    section: &str,
    mut data: serde_json::Value,
    notice: Option<&str>,
    status: axum::http::StatusCode,
) -> Result<Response> {
    data["section"] = serde_json::json!(section);
    data["notice"] = serde_json::json!(notice);
    let html = format::render().view(v, view, data)?;
    Ok((status, html).into_response())
}

/// The backup bucket's form, with the saved values and an optional notice.
///
/// # Errors
/// Database or template failure.
pub async fn bucket_form(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    status: axum::http::StatusCode,
) -> Result<Response> {
    let backups = super::backups::section(ctx, None).await?;
    form_page(
        v,
        "settings/bucket.html",
        "general",
        serde_json::json!({"backups": backups}),
        notice,
        status,
    )
}

async fn bucket(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    bucket_form(&ctx, &v, None, axum::http::StatusCode::OK).await
}

async fn github_form(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    status: axum::http::StatusCode,
) -> Result<Response> {
    let saved = crate::github::token(&ctx.db, &key(ctx)?)
        .await
        .is_ok_and(|t| t.is_some());
    form_page(
        v,
        "settings/github.html",
        "general",
        serde_json::json!({"github_saved": saved}),
        notice,
        status,
    )
}

async fn github(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    github_form(&ctx, &v, None, axum::http::StatusCode::OK).await
}

/// The Settings page, with an optional notice about the backup bucket.
///
/// # Errors
/// Database or template failure.
pub async fn view(
    ctx: &AppContext,
    v: &Views,
    notice: Option<&str>,
    status: axum::http::StatusCode,
) -> Result<Response> {
    page(ctx, v, BACKUPS, notice, status).await
}

fn key(ctx: &AppContext) -> Result<SecretKey> {
    ctx.shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))
}

async fn page(
    ctx: &AppContext,
    v: &Views,
    template: &str,
    notice: Option<&str>,
    status: axum::http::StatusCode,
) -> Result<Response> {
    let github_saved = crate::github::token(&ctx.db, &key(ctx)?)
        .await
        .is_ok_and(|t| t.is_some());
    let backups = super::backups::section(ctx, None).await?;
    let s = ctx
        .shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))?;
    let html = format::render().view(
        v,
        template,
        data!({
            "section": "general",
            "backups": backups,
            "backup_notice": notice,
            "notice": notice,
            "panel_domain": s.panel_domain.as_deref().unwrap_or(NOT_SET),
            "has_panel_domain": s.panel_domain.is_some(),
            "public_ip": s.public_ip.map_or_else(|| NOT_SET.to_string(), |ip| ip.to_string()),
            "acme_email": s.acme_email.as_deref().unwrap_or(NOT_SET),
            "base_domain": s.base_domain.as_deref().unwrap_or(NOT_SET),
            "health_timeout_secs": s.health_timeout_secs,
            "version": env!("CARGO_PKG_VERSION"),
            "github_saved": github_saved,
        }),
    )?;
    Ok((status, html).into_response())
}

#[derive(serde::Deserialize)]
struct GithubForm {
    #[serde(default)]
    github_token: String,
}

async fn save_github(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<GithubForm>,
) -> Result<Response> {
    let token = f.github_token.trim();
    if token.is_empty() {
        let msg = "Paste a token to save.";
        let status = axum::http::StatusCode::UNPROCESSABLE_ENTITY;
        return github_form(&ctx, &v, Some(msg), status).await;
    }
    crate::github::save_token(&ctx.db, &key(&ctx)?, token).await?;
    format::redirect("/settings")
}

async fn delete_github(State(ctx): State<AppContext>) -> Result<Response> {
    crate::github::delete_token(&ctx.db).await?;
    format::redirect("/settings")
}

/// The server values' form: what is typed, and the environment's values an
/// empty field falls back to.
fn general_form(
    ctx: &AppContext,
    v: &Views,
    form: &OverridesForm,
    notice: Option<&str>,
    status: axum::http::StatusCode,
) -> Result<Response> {
    let env = Settings::from_ctx(ctx)?;
    let data = serde_json::json!({
        "form": form,
        "env": {
            "panel_domain": env.panel_domain,
            "public_ip": env.public_ip,
            "acme_email": env.acme_email,
            "base_domain": env.base_domain,
            "health_timeout_secs": env.health_timeout_secs,
        },
    });
    form_page(v, "settings/general.html", "general", data, notice, status)
}

async fn general(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let saved = Overrides::load(&ctx.db, &key(&ctx)?).await?;
    general_form(&ctx, &v, &saved.form(), None, axum::http::StatusCode::OK)
}

/// Why a typed domain clashes with a name in use.
async fn clash(ctx: &AppContext, o: &Overrides, next: &Settings) -> Result<Option<String>> {
    use crate::routing::{Asker, Reserved};
    if let Some(d) = &o.panel_domain {
        // Every base domain but the one being typed, which is checked below.
        let mut reserved = Reserved::load(&ctx.db, &Settings::from_ctx(ctx)?).await?;
        reserved.panel_domain = None;
        let why = crate::models::apps::domain_refused(&ctx.db, d, &reserved, Asker::default());
        if let Some(why) = why.await? {
            return Ok(Some(why));
        }
    }
    match &o.base_domain {
        Some(_) => Ok(crate::routing::panel_base_refused(&ctx.db, next).await?),
        None => Ok(None),
    }
}

/// Save the server values; every reader and Caddy take them now.
async fn save_general(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Form(f): Form<OverridesForm>,
) -> Result<Response> {
    let refuse = |why: &str| {
        let status = axum::http::StatusCode::UNPROCESSABLE_ENTITY;
        general_form(&ctx, &v, &f, Some(why), status)
    };
    let o = match Overrides::parse(&f) {
        Ok(o) => o,
        Err(why) => return refuse(why),
    };
    let next = Settings::from_ctx(&ctx)?.with(&o);
    if let Some(why) = clash(&ctx, &o, &next).await? {
        return refuse(&why);
    }
    o.save(&ctx.db, &key(&ctx)?).await?;
    ctx.shared_store.insert(next);
    // Saved even when Caddy is out of reach: its next sync takes it.
    match crate::deploy::Deps::from_ctx(&ctx)?
        .sync_proxy(&ctx.db)
        .await
    {
        Ok(()) => format::redirect("/settings"),
        Err(e) => {
            let msg =
                format!("Saved. Caddy has not taken it yet: {e}. It does on the next deploy.");
            page(&ctx, &v, GENERAL, Some(&msg), axum::http::StatusCode::OK).await
        }
    }
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/settings", get(show))
        .add("/settings/backups", get(backups))
        .add("/settings/general", get(general))
        .add("/settings/general", post(save_general))
        .add("/settings/bucket", get(bucket))
        .add("/settings/github", get(github))
        .add("/settings/github", post(save_github))
        .add("/settings/github/delete", post(delete_github))
}
