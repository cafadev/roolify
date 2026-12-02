//! One-click services: browse Coolify's templates, then install one as a
//! Compose app with its generated secrets.

use axum::http::{header, HeaderMap, StatusCode};
use loco_rs::prelude::*;
use serde::Deserialize;

use crate::{
    catalog::{self, Entry, Template},
    deploy,
    models::{
        _entities::apps as app_rows,
        apps::{self, validate_slug, FormErrors},
        env_vars, projects,
        projects::DEFAULT_ID,
    },
    secrets::SecretKey,
    views::Views,
};

#[derive(Debug, Default, Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
}

fn card(t: &Template) -> serde_json::Value {
    serde_json::json!({"name": t.name, "slogan": t.slogan, "category": t.category, "tested": t.tested, "logo": t.logo})
}

/// A template's vendored logo. They change only with a re-vendor, so the
/// browser keeps them; the CSP stops an SVG opened on its own from running.
async fn logo(Path(file): Path<String>) -> Result<Response> {
    let bytes = catalog::logo(&file).ok_or(Error::NotFound)?;
    let kind = match file.rsplit_once('.').map(|(_, ext)| ext) {
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("webp") => "image/webp",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("ico") => "image/x-icon",
        _ => return Err(Error::NotFound),
    };
    Ok((
        [
            (header::CONTENT_TYPE, kind),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        bytes,
    )
        .into_response())
}

async fn project(ctx: &AppContext, slug: &str) -> Result<projects::Model> {
    projects::Model::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or(Error::NotFound)
}

async fn index(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Query(s): Query<Search>,
) -> Result<Response> {
    let p = project(&ctx, &slug).await?;
    let all = catalog::list()?;
    let q = s.q.trim().to_lowercase();
    let matches = |t: &&Entry| {
        q.is_empty()
            || [&t.name, &t.slogan, &t.category]
                .iter()
                .any(|f| f.to_lowercase().contains(&q))
    };
    let (tested, untested): (Vec<&Entry>, Vec<&Entry>) =
        all.iter().filter(matches).partition(|t| t.tested);
    format::render().view(
        &v,
        "services/index.html",
        data!({
            "project": p, "section": "apps", "q": s.q.trim(), "tested": tested,
            "untested": untested, "total": all.len(),
        }),
    )
}

#[derive(Debug, Default, Deserialize, serde::Serialize)]
pub struct ServiceForm {
    #[serde(default)]
    pub template: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub project_id: String,
}

async fn form_view(
    ctx: &AppContext,
    v: &Views,
    t: &Template,
    form: &ServiceForm,
    errors: &FormErrors,
    status: StatusCode,
) -> Result<Response> {
    let p = projects::Entity::find_by_id(form.project_id.parse().unwrap_or(DEFAULT_ID))
        .one(&ctx.db)
        .await?;
    let services = crate::compose::services(&t.compose).unwrap_or_default();
    let html = format::render().view(
        v,
        "services/new.html",
        data!({
            "project": p, "section": "apps", "template": card(t), "services": services,
            "public": catalog::public(t).map(|(s, p)| serde_json::json!({"service": s, "port": p})), "form": form, "errors": errors,
        }),
    )?;
    Ok((status, html).into_response())
}

async fn new(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path((slug, name)): Path<(String, String)>,
) -> Result<Response> {
    let p = project(&ctx, &slug).await?;
    let t = catalog::find(&name)?.ok_or(Error::NotFound)?;
    let form = ServiceForm {
        slug: t.name.clone(),
        template: t.name.clone(),
        project_id: p.id.to_string(),
    };
    form_view(&ctx, &v, &t, &form, &FormErrors::new(), StatusCode::OK).await
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    headers: HeaderMap,
    Form(form): Form<ServiceForm>,
) -> Result<Response> {
    let t = catalog::find(form.template.trim())?.ok_or(Error::NotFound)?;
    let slug = form.slug.trim();
    let mut errors = FormErrors::new();
    if let Err(e) = validate_slug(slug) {
        errors.insert("slug", e.to_string());
    } else if apps::Model::find_by_slug(&ctx.db, slug).await?.is_some() {
        errors.insert("slug", format!("{slug} is already taken."));
    }
    let project = projects::Entity::find_by_id(form.project_id.parse().unwrap_or(DEFAULT_ID))
        .one(&ctx.db)
        .await?;
    let (Some(project), true) = (project, errors.is_empty()) else {
        if errors.is_empty() {
            errors.insert("slug", "Pick a project.".into());
        }
        return form_view(
            &ctx,
            &v,
            &t,
            &form,
            &errors,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    };
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let compose = catalog::normalize(&t.compose)?;
    let public = catalog::public(&t);
    let txn = ctx.db.begin().await?;
    let app = app_rows::ActiveModel {
        slug: Set(slug.to_string()),
        kind: Set("compose".into()),
        image: Set(String::new()),
        port: Set(public.as_ref().map_or(0, |(_, p)| i64::from(*p))),
        compose: Set(Some(compose)),
        compose_service: Set(public.map(|(s, _)| s)),
        project_id: Set(project.id),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    for (k, value) in catalog::secrets(&t.compose) {
        env_vars::ActiveModel {
            app_id: Set(app.id),
            key: Set(k),
            value_sealed: Set(key.seal(&value)),
            ..Default::default()
        }
        .insert(&txn)
        .await?;
    }
    txn.commit().await?;
    deploy::enqueue(&ctx, app.id, None).await?;
    super::navigate(&headers, &format!("/apps/{}", app.slug))
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/projects/{slug}/services/new", get(index))
        .add("/projects/{slug}/services/new/{template}", get(new))
        .add("/services", post(create))
        .add("/catalog/logos/{file}", get(logo))
}
