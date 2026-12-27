//! One-click databases: create the app, its data volume and credentials,
//! then queue its first deploy.

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;

use crate::views::Views;
use serde::Deserialize;

use super::session::Member;
use crate::{
    deploy,
    models::{
        _entities::apps as app_rows,
        apps::{self, validate_slug, FormErrors},
        databases::{self, KINDS},
        projects,
        projects::DEFAULT_ID,
        users::Role,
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
    /// The App of the project it joins, by slug.
    #[serde(default)]
    pub group: String,
    /// Where it runs; see [`crate::models::servers::pick`].
    #[serde(default)]
    pub server: Option<String>,
    /// The image to run; empty means the engine's default.
    #[serde(default)]
    pub image: String,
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
    let app_groups = crate::models::groups::choices(&ctx.db, project_id, form.group.trim()).await?;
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
    let group = crate::models::groups::find_by_slug(&ctx.db, form.group.trim()).await?;
    let servers =
        crate::models::servers::choices(&ctx.db, form.server.as_deref(), group.map(|g| g.id))
            .await?;
    let html = format::render().view(
        v,
        "databases/new.html",
        data!({"form": form, "errors": errors, "kinds": kinds, "project": project, "section": "apps", "app_groups": app_groups, "engine": engine, "image": image, "servers": servers, "server_error": errors.get("server")}),
    )?;
    Ok((status, html).into_response())
}

#[derive(Deserialize, Default)]
struct KindQuery {
    #[serde(default)]
    kind: String,
    /// The App it joins, by slug.
    #[serde(default)]
    app: String,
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
        group: q.app.trim().into(),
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
    match create_database(&ctx, &form).await? {
        Ok((app, _)) => super::navigate(&headers, &format!("/apps/{}", app.slug)),
        Err(errors) => form_view(&ctx, &v, &form, &errors, StatusCode::UNPROCESSABLE_ENTITY).await,
    }
}

/// Make the database `form` describes, with its volume and generated
/// credentials, and queue its first deploy: the component and that
/// deploy's id, or why not, by field. For the panel and the API alike.
///
/// # Errors
/// Database failure.
pub(crate) async fn create_database(
    ctx: &AppContext,
    form: &DatabaseForm,
) -> Result<std::result::Result<(app_rows::Model, i64), FormErrors>> {
    let name = form.slug.trim();
    let mut errors = FormErrors::new();
    let group = match form.group.trim() {
        "" => None,
        g => crate::models::groups::find_by_slug(&ctx.db, g)
            .await?
            .filter(|g| g.project_id.to_string() == form.project_id.trim()),
    };
    // Without its App there is nothing to check the rest against.
    let Some(group) = group else {
        return Ok(Err(FormErrors::from([(
            "group",
            crate::models::groups::PICK_ONE.into(),
        )])));
    };
    let slug = crate::models::groups::component_slug(&group.slug, name);
    let slug = slug.as_str();
    let used = crate::models::groups::components(&ctx.db, group.id)
        .await?
        .iter()
        .any(|c| c.name.as_deref() == Some(name));
    if used {
        errors.insert("slug", format!("{name} is already used in this App."));
    } else if let Err(e) = validate_slug(slug) {
        errors.insert("slug", e.to_string());
    } else if apps::Model::slug_taken(&ctx.db, slug, None).await? {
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
    let server_id =
        match crate::models::servers::pick(&ctx.db, form.server.as_deref(), group.id).await? {
            Ok(server) => server,
            Err(why) => {
                errors.insert("server", why);
                None
            }
        };
    let (Some(kind), true) = (kind, errors.is_empty()) else {
        return Ok(Err(errors));
    };
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let app = databases::insert(
        &ctx.db,
        &key,
        databases::New {
            slug,
            name,
            group_id: group.id,
            server_id,
            kind,
            image,
            project_id: group.project_id,
        },
    )
    .await?;
    let deployment = deploy::enqueue(ctx, app.id, None).await?;
    Ok(Ok((app, deployment)))
}

#[derive(Deserialize, Default)]
pub struct PublicPortForm {
    #[serde(default)]
    pub port: String,
    /// The warning's checkbox; present only when ticked.
    #[serde(default)]
    pub confirm: Option<String>,
}

/// The database named in the URL, for an Admin; otherwise the 403 page.
async fn admin_database(
    ctx: &AppContext,
    member: &Member,
    slug: &str,
) -> Result<std::result::Result<app_rows::Model, Response>> {
    if let Err(r) = member.require(Role::Admin) {
        return Ok(Err(r));
    }
    let app = apps::Model::find_by_slug(&ctx.db, slug)
        .await?
        .filter(|a| databases::find(&a.kind).is_some())
        .ok_or(Error::NotFound)?;
    Ok(Ok(app))
}

/// Open a database's port on every interface of its server, after the
/// warning is ticked and the password holds up.
async fn open_public_port(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    member: Member,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(form): Form<PublicPortForm>,
) -> Result<Response> {
    let app = match admin_database(&ctx, &member, &slug).await? {
        Ok(app) => app,
        Err(forbidden) => return Ok(forbidden),
    };
    let port = form
        .port
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|p| *p >= 1024)
        .map(i64::from);
    let taken = match port {
        Some(p) => databases::public_port_holder(&ctx.db, &app, p).await?,
        None => None,
    };
    let vars = deploy::env(&deploy::Deps::from_ctx(&ctx)?, &app, None)
        .await?
        .into_iter()
        .collect();
    let refusal = if form.confirm.is_none() {
        Some("Tick the box to confirm you understand the risk.".to_string())
    } else if port.is_none() {
        Some("The port must be between 1024 and 65535.".into())
    } else if let Some(other) = taken {
        Some(format!("That port is already published by {other}."))
    } else {
        databases::public_port_refusal(&app, &app.image, &vars)
    };
    if let Some(why) = refusal {
        return refused(&ctx, &v, &slug, form.port.trim(), &why).await;
    }
    let id = app.id;
    let mut row: app_rows::ActiveModel = app.into();
    row.public_port = Set(port);
    // Two Admins opening the same port at once: the database decides.
    match row.update(&ctx.db).await {
        Err(e) if databases::port_taken(&e) => {
            return refused(
                &ctx,
                &v,
                &slug,
                form.port.trim(),
                "That port is already published by another database.",
            )
            .await;
        }
        r => r?,
    };
    tracing::info!(
        user = %member.0.email,
        app = %slug,
        port = port.unwrap_or_default(),
        "database public port opened"
    );
    deploy::enqueue(&ctx, id, None).await?;
    super::navigate(&headers, &format!("/apps/{slug}"))
}

/// The Overview again, with why the port did not open.
async fn refused(
    ctx: &AppContext,
    v: &Views,
    slug: &str,
    typed: &str,
    why: &str,
) -> Result<Response> {
    let page = super::apps::overview_typed(ctx, v, slug, false, Some(why), Some(typed)).await?;
    Ok((StatusCode::UNPROCESSABLE_ENTITY, page).into_response())
}

async fn close_public_port(
    State(ctx): State<AppContext>,
    member: Member,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    let app = match admin_database(&ctx, &member, &slug).await? {
        Ok(app) => app,
        Err(forbidden) => return Ok(forbidden),
    };
    // Fail closed: the container holding the port goes first, so a failed
    // redeploy leaves the database stopped, never published. If Docker
    // refuses, the row still says open, which is the truth.
    let engine = ctx
        .shared_store
        .get::<std::sync::Arc<dyn crate::engine::Engine>>()
        .ok_or_else(|| Error::string("engine missing"))?;
    let grace = std::time::Duration::from_secs(u64::try_from(app.grace_secs).unwrap_or(30));
    // No deploy, start or restart while the port's container goes.
    let held = crate::runtime::hold(&[app.id]).await;
    for name in engine.containers_for_app(&app.slug).await? {
        let slack = crate::runtime::ENGINE_SLACK;
        crate::runtime::within(grace + slack, engine.stop_graceful(&name, grace)).await?;
        crate::runtime::within(slack, engine.remove(&name)).await?;
    }
    drop(held);
    tracing::info!(
        user = %member.0.email,
        app = %app.slug,
        port = app.public_port.unwrap_or_default(),
        "database public port closed"
    );
    let id = app.id;
    let mut row: app_rows::ActiveModel = app.into();
    row.public_port = Set(None);
    row.update(&ctx.db).await?;
    deploy::enqueue(&ctx, id, None).await?;
    super::navigate(&headers, &format!("/apps/{slug}"))
}

#[derive(Deserialize, Default)]
struct AdoptQuery {
    /// A server's id; empty: this server.
    #[serde(default)]
    server: String,
    /// The App picked before coming here, by slug.
    #[serde(default)]
    app: String,
}

#[derive(Deserialize, Default)]
struct AdoptForm {
    #[serde(default)]
    server: String,
    #[serde(default)]
    container: String,
    /// The App it joins, by slug.
    #[serde(default)]
    app: String,
}

fn server_id(s: &str) -> Result<Option<i64>> {
    match s.trim() {
        "" => Ok(None),
        id => id
            .parse()
            .map(Some)
            .map_err(|_| Error::BadRequest("server".into())),
    }
}

async fn adopt_view(
    ctx: &AppContext,
    v: &Views,
    project: &projects::Model,
    server: Option<i64>,
    app: &str,
    error: Option<&str>,
    status: StatusCode,
) -> Result<Response> {
    let servers: Vec<_> = crate::models::servers::Entity::find()
        .order_by_asc(crate::models::servers::Column::Name)
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|s| serde_json::json!({"id": s.id, "name": s.name, "selected": Some(s.id) == server}))
        .collect();
    let (candidates, unreachable) = match crate::adopt::candidates(ctx, server).await {
        Ok(c) => (c, None),
        Err(e) => (Vec::new(), Some(e.to_string())),
    };
    let app_groups = crate::models::groups::choices(&ctx.db, project.id, app).await?;
    let html = format::render().view(
        v,
        "databases/adopt.html",
        data!({"app_groups": app_groups, "project": project, "section": "apps", "servers": servers, "server": server,
            "candidates": candidates, "unreachable": unreachable, "error": error}),
    )?;
    Ok((status, html).into_response())
}

/// The running PostgreSQL and Redis containers of a server Roolify does not
/// manage, to adopt in place. Admins only.
async fn adopt_page(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    member: Member,
    Path(slug): Path<String>,
    Query(q): Query<AdoptQuery>,
) -> Result<Response> {
    if let Err(r) = member.require(Role::Admin) {
        return Ok(r);
    }
    let p = projects::Model::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    let server = server_id(&q.server)?;
    adopt_view(&ctx, &v, &p, server, q.app.trim(), None, StatusCode::OK).await
}

async fn adopt(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    member: Member,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(form): Form<AdoptForm>,
) -> Result<Response> {
    if let Err(r) = member.require(Role::Admin) {
        return Ok(r);
    }
    let p = projects::Model::find_by_slug(&ctx.db, &slug)
        .await?
        .ok_or(Error::NotFound)?;
    let server = server_id(&form.server)?;
    let group = crate::models::groups::find_by_slug(&ctx.db, form.app.trim())
        .await?
        .filter(|g| g.project_id == p.id);
    let adopted = match &group {
        Some(g) => crate::adopt::adopt(&ctx, server, form.container.trim(), g, "").await?,
        None => Err(crate::models::groups::PICK_ONE.into()),
    };
    match adopted {
        Ok(app) => {
            super::audit::target(format!("{} -> {}", form.container.trim(), app.slug));
            super::navigate(&headers, &format!("/apps/{}", app.slug))
        }
        Err(why) => {
            adopt_view(
                &ctx,
                &v,
                &p,
                server,
                form.app.trim(),
                Some(&why),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

#[derive(Deserialize, Default)]
struct ReleaseForm {
    /// The warning's checkbox; present only when ticked.
    #[serde(default)]
    confirm: Option<String>,
}

/// Let Roolify recreate an adopted database's container on its next deploy,
/// once the warning is ticked.
async fn release(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    member: Member,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(form): Form<ReleaseForm>,
) -> Result<Response> {
    let app = match admin_database(&ctx, &member, &slug).await? {
        Ok(app) => app,
        Err(forbidden) => return Ok(forbidden),
    };
    if form.confirm.is_none() {
        return refused(
            &ctx,
            &v,
            &slug,
            "",
            "Tick the warning to release the container.",
        )
        .await;
    }
    crate::adopt::release(&ctx.db, app).await?;
    super::navigate(&headers, &format!("/apps/{slug}"))
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/projects/{slug}/databases/new", get(new))
        .add(
            "/projects/{slug}/databases/adopt",
            get(adopt_page).post(adopt),
        )
        .add("/apps/{slug}/adopted/release", post(release))
        .add("/databases", post(create))
        .add("/apps/{slug}/public-port", post(open_public_port))
        .add("/apps/{slug}/public-port/close", post(close_public_port))
}
