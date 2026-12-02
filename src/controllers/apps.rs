//! App pages: list, create, show, and env vars. Env values are sealed on
//! the way in and never rendered.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{
    models::{
        apps::{self, AppForm, FormErrors},
        env_vars,
    },
    proxy::sslip_host,
    secrets::SecretKey,
    settings::Settings,
};

fn settings(ctx: &AppContext) -> Result<Settings> {
    ctx.shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))
}

async fn app_or_404(ctx: &AppContext, slug: &str) -> Result<apps::Model> {
    apps::Model::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or(Error::NotFound)
}

async fn index(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
) -> Result<Response> {
    use sea_orm::QueryOrder;
    let list = apps::Entity::find()
        .order_by_asc(apps::Column::Slug)
        .all(&ctx.db)
        .await?;
    format::render().view(&v, "apps/index.html", data!({"apps": list}))
}

/// The new-app form's fields, with the typed values and any errors.
fn fields(form: &AppForm, errors: &FormErrors) -> serde_json::Value {
    let rows = [
        (
            "slug",
            "Name",
            "text",
            "Lowercase letters, digits and dashes.",
            &form.slug,
        ),
        (
            "image",
            "Docker image",
            "text",
            "For example ghcr.io/acme/web:1.2",
            &form.image,
        ),
        ("port", "Port the app listens on", "number", "", &form.port),
        (
            "domain",
            "Custom domain (optional)",
            "text",
            "Gets HTTPS from Let's Encrypt.",
            &form.domain,
        ),
        (
            "health_path",
            "Health check path (optional)",
            "text",
            "Without it, a TCP connect counts as healthy.",
            &form.health_path,
        ),
    ];
    rows.iter()
        .map(|(name, label, ty, hint, value)| {
            serde_json::json!({"name": name, "label": label, "type": ty, "hint": hint, "value": value, "error": errors.get(name)})
        })
        .collect()
}

async fn new(ViewEngine(v): ViewEngine<TeraView>) -> Result<Response> {
    let fields = fields(&AppForm::default(), &FormErrors::new());
    format::render().view(&v, "apps/new.html", data!({"fields": fields}))
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    headers: axum::http::HeaderMap,
    Form(form): Form<AppForm>,
) -> Result<Response> {
    let settings = settings(&ctx)?;
    match form
        .validate(&ctx.db, settings.panel_domain.as_deref())
        .await
    {
        Ok(row) => {
            let app = row.insert(&ctx.db).await?;
            super::navigate(&headers, &format!("/apps/{}", app.slug))
        }
        Err(Ok(errors)) => {
            let html = format::render().view(
                &v,
                "apps/new.html",
                data!({"fields": fields(&form, &errors)}),
            )?;
            Ok((StatusCode::UNPROCESSABLE_ENTITY, html).into_response())
        }
        Err(Err(db)) => Err(db.into()),
    }
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    let address = settings(&ctx)?
        .public_ip
        .map(|ip| format!("http://{}", sslip_host(Some(&app.slug), ip)));
    let env = env_vars::for_app(&ctx.db, app.id).await?;
    let deployments = super::deployments::recent(&ctx, app.id).await?;
    format::render().view(
        &v,
        "apps/show.html",
        data!({"app": app, "address": address, "env": env_rows(&env), "env_error": null, "env_key": "", "deployments": deployments}),
    )
}

/// Keys and update times only: the values never leave the server.
fn env_rows(env: &[env_vars::Model]) -> Vec<serde_json::Value> {
    env.iter()
        .map(|e| serde_json::json!({"key": e.key, "updated_at": e.updated_at.format("%Y-%m-%d %H:%M").to_string()}))
        .collect()
}

#[derive(Deserialize)]
pub struct EnvForm {
    pub key: String,
    #[serde(default)]
    pub value: String,
}

async fn env_list(
    ctx: &AppContext,
    v: &TeraView,
    app: &apps::Model,
    status: StatusCode,
    error: Option<String>,
    typed_key: &str,
) -> Result<Response> {
    let env = env_vars::for_app(&ctx.db, app.id).await?;
    let html = format::render().view(
        v,
        "apps/_env_list.html",
        data!({"app": app, "env": env_rows(&env), "env_error": error, "env_key": typed_key}),
    )?;
    Ok((status, html).into_response())
}

async fn env_upsert(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path(slug): Path<String>,
    Form(form): Form<EnvForm>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    let key = form.key.trim();
    if let Err(e) = env_vars::validate_key(key) {
        return env_list(
            &ctx,
            &v,
            &app,
            StatusCode::UNPROCESSABLE_ENTITY,
            Some(e.to_string()),
            key,
        )
        .await;
    }
    let sealed = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?
        // Browsers send textarea line breaks as CRLF; store what was typed.
        .seal(&form.value.replace("\r\n", "\n"));
    env_vars::upsert(&ctx.db, app.id, key, sealed).await?;
    env_list(&ctx, &v, &app, StatusCode::OK, None, "").await
}

async fn env_delete(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path((slug, key)): Path<(String, String)>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    env_vars::remove(&ctx.db, app.id, &key).await?;
    env_list(&ctx, &v, &app, StatusCode::OK, None, "").await
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/apps", get(index))
        .add("/apps", post(create))
        .add("/apps/new", get(new))
        .add("/apps/{slug}", get(show))
        .add("/apps/{slug}/env", post(env_upsert))
        .add("/apps/{slug}/env/{key}", delete(env_delete))
}
