//! App pages: list, create, show, and env vars. Env values are sealed on
//! the way in and never rendered.

use axum::http::StatusCode;
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{
    models::{
        _entities::projects as project_rows,
        apps::{self, AppForm, FormErrors},
        env_vars, projects,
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

fn selected_project(form: &AppForm) -> i64 {
    form.project_id
        .trim()
        .parse()
        .unwrap_or(projects::DEFAULT_ID)
}

async fn new_view(
    ctx: &AppContext,
    v: &TeraView,
    form: &AppForm,
    errors: &FormErrors,
    status: StatusCode,
    from: Option<&projects::Model>,
) -> Result<Response> {
    let options = super::projects::options(ctx, selected_project(form)).await?;
    let html = format::render().view(
        v,
        "apps/new.html",
        data!({"fields": fields(form, errors), "projects": options, "project_error": errors.get("project_id"), "project": from}),
    )?;
    Ok((status, html).into_response())
}

async fn new(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
) -> Result<Response> {
    new_view(
        &ctx,
        &v,
        &AppForm::default(),
        &FormErrors::new(),
        StatusCode::OK,
        None,
    )
    .await
}

async fn new_in_project(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let p = projects::Model::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    let form = AppForm {
        project_id: p.id.to_string(),
        ..AppForm::default()
    };
    new_view(
        &ctx,
        &v,
        &form,
        &FormErrors::new(),
        StatusCode::OK,
        Some(&p),
    )
    .await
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
            new_view(
                &ctx,
                &v,
                &form,
                &errors,
                StatusCode::UNPROCESSABLE_ENTITY,
                None,
            )
            .await
        }
        Err(Err(db)) => Err(db.into()),
    }
}

/// What every page of an app shares: the app, its project for the way
/// back, and which section of the app bar is current.
///
/// # Errors
/// Database failure.
pub async fn frame(
    ctx: &AppContext,
    app: &apps::Model,
    section: &str,
) -> Result<serde_json::Value> {
    let project = project_rows::Entity::find_by_id(app.project_id)
        .one(&ctx.db)
        .await?;
    Ok(serde_json::json!({"app": app, "project": project, "section": section}))
}

/// The app named in the URL and its frame.
///
/// # Errors
/// Not found, or a database failure.
pub async fn page(
    ctx: &AppContext,
    slug: &str,
    section: &str,
) -> Result<(apps::Model, serde_json::Value)> {
    let app = app_or_404(ctx, slug).await?;
    let data = frame(ctx, &app, section).await?;
    Ok((app, data))
}

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let (app, mut data) = page(&ctx, &slug, "overview").await?;
    let address = settings(&ctx)?
        .public_ip
        .map(|ip| format!("http://{}", sslip_host(Some(&app.slug), ip)));
    let engine = ctx
        .shared_store
        .get::<std::sync::Arc<dyn crate::engine::Engine>>()
        .ok_or_else(|| Error::string("engine missing"))?;
    let status = crate::status::states(&ctx.db, engine.as_ref(), std::slice::from_ref(&app))
        .await?
        .remove(&app.id);
    let accents: Vec<serde_json::Value> = status
        .iter()
        .filter(|s| s.deploying.is_some() || s.state == crate::status::AppState::Down)
        .map(|s| serde_json::json!({"app": app, "project": data["project"]["name"], "status": s, "here": true}))
        .collect();
    data["address"] = serde_json::json!(address);
    data["status"] = serde_json::json!(status);
    data["accents"] = serde_json::json!(accents);
    format::render().view(&v, "apps/show.html", data)
}

async fn environment(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let (app, mut data) = page(&ctx, &slug, "environment").await?;
    let env = env_vars::for_app(&ctx.db, app.id).await?;
    data["env"] = serde_json::json!(env_rows(&env));
    data["env_error"] = serde_json::Value::Null;
    data["env_key"] = serde_json::json!("");
    format::render().view(&v, "apps/environment.html", data)
}

async fn app_settings(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<TeraView>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let (app, mut data) = page(&ctx, &slug, "settings").await?;
    data["projects"] = serde_json::json!(super::projects::options(&ctx, app.project_id).await?);
    format::render().view(&v, "apps/settings.html", data)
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

#[derive(Deserialize)]
pub struct MoveForm {
    pub project_id: i64,
}

async fn move_app(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    headers: axum::http::HeaderMap,
    Form(form): Form<MoveForm>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    let target = project_rows::Entity::find_by_id(form.project_id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| Error::BadRequest("Pick a project.".into()))?;
    apps::ActiveModel {
        id: sea_orm::ActiveValue::Unchanged(app.id),
        project_id: sea_orm::ActiveValue::Set(target.id),
        ..Default::default()
    }
    .update(&ctx.db)
    .await?;
    super::navigate(&headers, &format!("/apps/{}", app.slug))
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/projects/{slug}/apps/new", get(new_in_project))
        .add("/apps/{slug}/project", post(move_app))
        .add("/apps", get(index))
        .add("/apps", post(create))
        .add("/apps/new", get(new))
        .add("/apps/{slug}", get(show))
        .add("/apps/{slug}/environment", get(environment))
        .add("/apps/{slug}/settings", get(app_settings))
        .add("/apps/{slug}/env", post(env_upsert))
        .add("/apps/{slug}/env/{key}", delete(env_delete))
}
