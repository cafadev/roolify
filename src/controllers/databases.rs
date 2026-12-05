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
    /// An App of the project to join; empty makes a new App.
    #[serde(default)]
    pub group: String,
    /// The image to run; empty means the engine's default.
    #[serde(default)]
    pub image: String,
    /// The environment a new App lands in, by name; empty for the first.
    #[serde(default)]
    pub environment: String,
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
    let app_groups: Vec<_> = crate::models::groups::Entity::find()
        .filter(crate::models::groups::Column::ProjectId.eq(project_id))
        .order_by_asc(crate::models::groups::Column::Name)
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|g| serde_json::json!({"slug": g.slug, "name": g.name, "selected": g.slug == form.group}))
        .collect();
    // A known engine gets a page of its own: its name, its image and the
    // tags to switch to; otherwise the person picks the engine first.
    let engine = databases::find(&form.kind).map(|k| {
        let repo = k.image.split_once(':').map_or(k.image, |(r, _)| r);
        serde_json::json!({"kind": k.kind, "label": k.label, "repo": repo, "tags": k.tags})
    });
    let image = match (form.image.trim(), databases::find(&form.kind)) {
        ("", Some(k)) => k.image.to_string(),
        (i, _) => i.to_string(),
    };
    let html = format::render().view(
        v,
        "databases/new.html",
        data!({"form": form, "errors": errors, "kinds": kinds, "project": project, "section": "apps", "app_groups": app_groups, "engine": engine, "image": image}),
    )?;
    Ok((status, html).into_response())
}

#[derive(Deserialize, Default)]
struct KindQuery {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    env: String,
}

async fn new(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Query(q): Query<KindQuery>,
) -> Result<Response> {
    let p = projects::Model::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    let form = DatabaseForm {
        kind: q.kind.trim().into(),
        project_id: p.id.to_string(),
        environment: q.env.trim().into(),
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
    let name = form.slug.trim();
    let mut errors = FormErrors::new();
    let group = match form.group.trim() {
        "" => None,
        g => crate::models::groups::find_by_slug(&ctx.db, g)
            .await?
            .filter(|g| g.project_id.to_string() == form.project_id.trim()),
    };
    if !form.group.trim().is_empty() && group.is_none() {
        errors.insert("group", "Pick an App of this project.".into());
    }
    // Inside an App the typed name is the short name; the slug gets the
    // App's prefix so it stays unique on the host.
    let slug = match &group {
        Some(g) => format!("{}-{name}", g.slug),
        None => name.to_string(),
    };
    let slug = slug.as_str();
    if let Some(g) = &group {
        let used = crate::models::groups::components(&ctx.db, g.id)
            .await?
            .iter()
            .any(|c| c.name.as_deref() == Some(name));
        if used {
            errors.insert("slug", format!("{name} is already used in this App."));
        }
    }
    if let Err(e) = validate_slug(slug) {
        errors.insert("slug", e.to_string());
    } else if apps::Model::find_by_slug(&ctx.db, slug).await?.is_some()
        || (group.is_none()
            && crate::models::groups::find_by_slug(&ctx.db, slug)
                .await?
                .is_some())
    {
        errors.insert("slug", format!("{slug} is already taken."));
    }
    let kind = databases::find(form.kind.trim());
    if kind.is_none() {
        errors.insert("kind", "Pick a database.".into());
    }
    let image = match (form.image.trim(), kind) {
        ("", Some(k)) => k.image,
        (i, _) => i,
    };
    if let Err(e) = apps::validate_image(image) {
        errors.insert("image", e.into());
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
        name: Set(Some(name.to_string())),
        group_id: Set(group.as_ref().map(|g| g.id)),
        kind: Set(kind.kind.to_string()),
        image: Set(image.to_string()),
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
    if group.is_none() {
        crate::models::groups::place(&ctx.db, &app, form.environment.trim()).await?;
    }
    deploy::enqueue(&ctx, app.id, None).await?;
    super::navigate(&headers, &format!("/apps/{}", app.slug))
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/projects/{slug}/databases/new", get(new))
        .add("/databases", post(create))
}
