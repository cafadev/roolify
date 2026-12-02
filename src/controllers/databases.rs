//! One-click databases: create the app, its data volume and credentials,
//! then queue its first deploy.

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;

use crate::views::Views;
use serde::Deserialize;

use crate::{
    deploy,
    models::{
        _entities::{app_volumes, apps as app_rows},
        apps::{self, validate_slug, FormErrors},
        databases::{self, KINDS},
        env_vars, projects,
        projects::DEFAULT_ID,
    },
    secrets::SecretKey,
};

#[derive(Debug, Default, Deserialize, serde::Serialize)]
pub struct DatabaseForm {
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub project_id: String,
}

async fn form_view(
    ctx: &AppContext,
    v: &Views,
    form: &DatabaseForm,
    errors: &FormErrors,
    status: StatusCode,
) -> Result<Response> {
    let project_id = form.project_id.parse().unwrap_or(DEFAULT_ID);
    let project = projects::Entity::find_by_id(project_id)
        .one(&ctx.db)
        .await?;
    let kinds: Vec<_> = KINDS
        .iter()
        .map(|k| serde_json::json!({"kind": k.kind, "label": k.label, "selected": k.kind == form.kind}))
        .collect();
    let html = format::render().view(
        v,
        "databases/new.html",
        data!({"form": form, "errors": errors, "kinds": kinds, "project": project, "section": "apps"}),
    )?;
    Ok((status, html).into_response())
}

async fn new(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let p = projects::Model::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    let form = DatabaseForm {
        kind: "postgres".into(),
        project_id: p.id.to_string(),
        ..DatabaseForm::default()
    };
    form_view(&ctx, &v, &form, &FormErrors::new(), StatusCode::OK).await
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    headers: HeaderMap,
    Form(form): Form<DatabaseForm>,
) -> Result<Response> {
    let slug = form.slug.trim();
    let mut errors = FormErrors::new();
    if let Err(e) = validate_slug(slug) {
        errors.insert("slug", e.to_string());
    } else if apps::Model::find_by_slug(&ctx.db, slug).await?.is_some() {
        errors.insert("slug", format!("{slug} is already taken."));
    }
    let kind = databases::find(form.kind.trim());
    if kind.is_none() {
        errors.insert("kind", "Pick a database.".into());
    }
    let project = projects::Entity::find_by_id(form.project_id.parse().unwrap_or(DEFAULT_ID))
        .one(&ctx.db)
        .await?;
    if project.is_none() {
        errors.insert("project_id", "Pick a project.".into());
    }
    let (Some(kind), Some(project), true) = (kind, project, errors.is_empty()) else {
        return form_view(&ctx, &v, &form, &errors, StatusCode::UNPROCESSABLE_ENTITY).await;
    };
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let password = databases::new_password();
    let txn = ctx.db.begin().await?;
    let app = app_rows::ActiveModel {
        slug: Set(slug.to_string()),
        kind: Set(kind.kind.to_string()),
        image: Set(kind.image.to_string()),
        port: Set(i64::from(kind.port)),
        project_id: Set(project.id),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    app_volumes::ActiveModel {
        app_id: Set(app.id),
        name: Set("data".into()),
        mount_path: Set(kind.data_path.into()),
        ..Default::default()
    }
    .insert(&txn)
    .await?;
    for (k, value) in kind.env(&password) {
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
        .add("/projects/{slug}/databases/new", get(new))
        .add("/databases", post(create))
}
