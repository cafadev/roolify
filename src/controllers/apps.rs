//! App pages: list, create, show, and env vars. Env values are sealed on
//! the way in and never rendered.

use axum::http::StatusCode;
use loco_rs::prelude::*;

use crate::views::Views;
use serde::Deserialize;

use super::session::Member;
use crate::{
    models::{
        _entities::projects as project_rows,
        apps::{self, AppForm, FormErrors, Role},
        env_vars, users,
    },
    proxy::sslip_host,
    routing::RoutingForm,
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
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    use sea_orm::QueryOrder;
    let list = apps::Entity::find()
        .filter(crate::scope::filter(apps::Column::ProjectId))
        .order_by_asc(apps::Column::Slug)
        .all(&ctx.db)
        .await?;
    format::render().view(&v, "apps/index.html", data!({"apps": list}))
}

/// The app form's fields by name, with the typed values and any errors.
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
        (
            "git_url",
            "Repository",
            "text",
            "SSH (git@github.com:acme/web.git) gets a deploy key. HTTPS works for public repos.",
            &form.git_url,
        ),
        (
            "git_branch",
            "Branch",
            "text",
            "Pushes to this branch deploy. Defaults to main.",
            &form.git_branch,
        ),
        (
            "compose_service",
            "Public service (optional)",
            "text",
            "The service Caddy routes to. Leave empty for a stack with no web page.",
            &form.compose_service,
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
            "domains",
            "More domains (optional)",
            "textarea",
            "One per line: a domain, or a domain and a path such as example.com/api, which takes /api and everything under it. Other components of this App may take other paths of the same domain. Each gets HTTPS from Let's Encrypt; the redirect and an uploaded certificate apply to the main domain only.",
            &form.domains,
        ),
        (
            "health_path",
            "Health check path (optional)",
            "text",
            "Without it, a TCP connect counts as healthy.",
            &form.health_path,
        ),
        (
            "name",
            "Name in the App",
            "text",
            "Other services reach this one by it, as in http://name:port.",
            &form.name,
        ),
        (
            "command",
            "Command (optional)",
            "text",
            "Replaces the image's command. Quotes work as in a shell; no shell runs.",
            &form.command,
        ),
        (
            "grace_secs",
            "Grace period (seconds)",
            "number",
            "How long the old container gets to finish its work after SIGTERM.",
            &form.grace_secs,
        ),
        (
            "schedule",
            "Schedule (optional)",
            "text",
            "Five fields in UTC: minute hour day month weekday. 0 2 * * * runs every night at 02:00. Empty: it runs only during a deploy.",
            &form.schedule,
        ),
        (
            "advanced",
            "Advanced (Compose syntax, optional)",
            "textarea",
            "entrypoint, user, working_dir, healthcheck, depends_on, ports and safe container options such as ulimits or shm_size. Applies on the next deploy.",
            &form.advanced,
        ),
        (
            "watch_paths",
            "Watch paths (optional)",
            "textarea",
            "Globs, one per line, such as services/api/** or Cargo.lock. A push deploys only when it changes a file under one; a push whose payload does not list its files always deploys. Empty: every push deploys.",
            &form.watch_paths,
        ),
        (
            "replicas",
            "Replicas",
            "number",
            "Copies of this component Swarm spreads over the nodes, 1 to 20. Applies on the next deploy.",
            &form.replicas,
        ),
        (
            "cpu_limit",
            "CPU limit (cores, optional)",
            "text",
            "Such as 0.5 or 2. Wins over cpus in Advanced.",
            &form.cpu_limit,
        ),
        (
            "mem_limit",
            "Memory limit (optional)",
            "text",
            "Such as 512m or 1g. Wins over mem_limit in Advanced.",
            &form.mem_limit,
        ),
    ];
    let map: serde_json::Map<String, serde_json::Value> = rows
        .iter()
        .map(|(name, label, ty, hint, value)| {
            (
                (*name).to_string(),
                serde_json::json!({"name": name, "label": label, "type": ty, "hint": hint, "value": value, "error": errors.get(name)}),
            )
        })
        .collect();
    serde_json::Value::Object(map)
}

/// What the component fields need: the chosen role, the "one at a time"
/// box, and the App's components a new one may take its image from.
///
/// # Errors
/// Database failure.
pub async fn component_data(
    ctx: &AppContext,
    form: &AppForm,
    errors: &FormErrors,
    group_id: i64,
    editing: Option<i64>,
) -> Result<serde_json::Value> {
    let saved = match editing {
        Some(id) => apps::Entity::find_by_id(id).one(&ctx.db).await?,
        None => None,
    };
    // An image stays on the server that built or pulled it, so a saved
    // component picks among those of its own.
    let sources: Vec<_> = crate::models::groups::components(&ctx.db, group_id)
        .await?
        .into_iter()
        .filter(|c| Some(c.id) != editing && c.image_from.is_none() && c.role() != Role::Job)
        .filter(|c| saved.as_ref().is_none_or(|s| s.server_id == c.server_id))
        .map(|c| {
            serde_json::json!({
                "id": c.id, "name": c.name.unwrap_or(c.slug),
                "selected": form.image_from.trim() == c.id.to_string(),
            })
        })
        .collect();
    let role = match form.role.trim() {
        "" => "public",
        r => r,
    };
    // On a Swarm server, a saved component says whether it runs as a
    // service (then it takes replicas) or why it stays a container.
    let swarm = match &saved {
        Some(app) if crate::swarm::on_swarm(&ctx.db, app).await? => serde_json::json!({
            "reason": crate::swarm::reason_for(&ctx.db, app).await?,
        }),
        _ => serde_json::Value::Null,
    };
    Ok(serde_json::json!({
        "swarm": swarm,
        "role": role, "roles": Role::ALL.map(Role::as_str),
        "reuse": form.is_reuse(), "sources": sources,
        "one_at_a_time": form.one_at_a_time.is_some(),
        "role_error": errors.get("role"), "image_from_error": errors.get("image_from"),
    }))
}

/// The form that adds a service to the App `form` names.
///
/// # Errors
/// Not found when it names none; database failure.
pub async fn new_view(
    ctx: &AppContext,
    v: &Views,
    form: &AppForm,
    errors: &FormErrors,
    status: StatusCode,
) -> Result<Response> {
    let small_host = crate::metrics::host_capacity(&settings(ctx)?)
        .is_some_and(|(mem, disk)| !crate::metrics::fits_builds(mem, disk));
    let group = crate::models::groups::find_by_slug(&ctx.db, form.group.trim())
        .await?
        .ok_or(Error::NotFound)?;
    let project = project_rows::Entity::find_by_id(group.project_id)
        .one(&ctx.db)
        .await?;
    let component = component_data(ctx, form, errors, group.id, None).await?;
    let html = format::render().view(
        v,
        "apps/new.html",
        data!({
            "server_error": errors.get("server"), "small_host": small_host,
            "fields": fields(form, errors), "git": form.is_git(), "compose": form.is_compose(),
            "compose_text": form.compose, "compose_error": errors.get("compose"),
            "project": project, "group": group, "component": component,
            "servers": crate::models::servers::choices(&ctx.db, form.server.as_deref(), Some(group.id)).await?,
        }),
    )?;
    Ok((status, html).into_response())
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Member(me): Member,
    headers: axum::http::HeaderMap,
    Form(form): Form<AppForm>,
) -> Result<Response> {
    // A service lives in an App someone made: the panel never makes one for it.
    let app = crate::models::groups::find_by_slug(&ctx.db, form.group.trim()).await?;
    if app.is_none() {
        return super::groups::app_first(&ctx, &v, &form.project_id).await;
    }
    match create_component(&ctx, &form, me.role() < users::Role::Admin).await? {
        Ok(app) => super::navigate(&headers, &format!("/apps/{}", app.slug)),
        Err(errors) => new_view(&ctx, &v, &form, &errors, StatusCode::UNPROCESSABLE_ENTITY).await,
    }
}

/// Make the component `form` describes in the App it names, for the panel and the API alike; `Err` holds why not, by field.
/// `screen` as in [`AppForm::validate`].
///
/// # Errors
/// Database failure.
pub(crate) async fn create_component(
    ctx: &AppContext,
    form: &AppForm,
    screen: bool,
) -> Result<std::result::Result<apps::Model, FormErrors>> {
    let settings = settings(ctx)?;
    let reserved = crate::routing::Reserved::load(&ctx.db, &settings).await?;
    let row = match form.validate(&ctx.db, &reserved, screen).await {
        Ok(row) => row,
        Err(Ok(errors)) => return Ok(Err(errors)),
        Err(Err(db)) => return Err(db.into()),
    };
    let app = row.insert(&ctx.db).await?;
    if app.is_git() {
        git_credentials(ctx, &app, true).await?;
    }
    // Git set its deploy key.
    Ok(Ok(app_or_404(ctx, &app.slug).await?))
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
    let group = match app.group_id {
        Some(g) => {
            crate::models::groups::Entity::find_by_id(g)
                .one(&ctx.db)
                .await?
        }
        None => None,
    };
    let migrating = crate::migrate::origin(ctx, app.id).await?.is_some();
    Ok(serde_json::json!({
        "app": app, "project": project, "group": group, "section": section,
        "migrating": migrating,
    }))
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

/// Where an action that redirects to an app's page leaves its notice for
/// that page, shown once.
pub const NOTICE: &str = "notice";

async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    session: Session,
    Path(slug): Path<String>,
) -> Result<Response> {
    let notice: Option<String> = session.get(NOTICE);
    let page = overview(&ctx, &v, &slug, false, notice.as_deref()).await?;
    if notice.is_none() {
        return Ok(page);
    }
    Ok((session.remove(NOTICE), page).into_response())
}

/// Show a database's connection URL with its password, this once.
async fn reveal(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    member: Member,
    Path(slug): Path<String>,
) -> Result<Response> {
    // An open port makes the password reachable from the internet.
    if let Some(r) = super::session::locked(member.0.role(), &app_or_404(&ctx, &slug).await?) {
        return Ok(r);
    }
    let mut res = overview(&ctx, &v, &slug, true, None).await?;
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(res)
}

/// How apps connect to a database app; the password masked unless `reveal`.
pub(crate) async fn connection(
    ctx: &AppContext,
    app: &apps::Model,
    reveal: bool,
) -> Result<Option<String>> {
    connection_at(ctx, app, reveal, None).await
}

/// The connection URL of database `db`, password included, for services
/// running on `readers`: its private name when they are all on its server,
/// else that server's address and its open public port, since no private
/// network crosses servers. The inner `Err` says why there is none.
///
/// # Errors
/// Database failure.
pub(crate) async fn connection_for(
    ctx: &AppContext,
    db: &apps::Model,
    readers: &[Option<i64>],
) -> Result<std::result::Result<String, String>> {
    let not_one = || format!("{} is not a database", db.slug);
    if readers.iter().all(|r| *r == db.server_id) {
        return Ok(connection(ctx, db, true).await?.ok_or_else(not_one));
    }
    let server = crate::deploy::Deps::server_of(&ctx.db, db).await?;
    let place = server
        .as_ref()
        .map_or_else(|| "the panel's host".to_string(), |s| s.name.clone());
    let Some(port) = db.public_port.and_then(|p| u16::try_from(p).ok()) else {
        return Ok(Err(if db.adopted_container.is_some() {
            format!("{} runs on {place}, another server, in an adopted container: set the variable by hand to an address that reaches it", db.slug)
        } else {
            format!(
                "{} runs on {place}, another server: open its public port on its Overview first",
                db.slug
            )
        }));
    };
    let Some(host) = crate::proxy::host_of(&settings(ctx)?, server.as_ref()) else {
        return Ok(Err(format!(
            "{} runs on {place}, which has no public address set",
            db.slug
        )));
    };
    Ok(connection_at(ctx, db, true, Some((host, port)))
        .await?
        .ok_or_else(not_one))
}

/// [`connection`] at a host and port, `None` being its private name.
async fn connection_at(
    ctx: &AppContext,
    app: &apps::Model,
    reveal: bool,
    at: Option<(String, u16)>,
) -> Result<Option<String>> {
    let Some(kind) = crate::models::databases::find(&app.kind) else {
        return Ok(None);
    };
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let vars = env_vars::for_app(&ctx.db, app.id).await?;
    let var = |name: &str| {
        vars.iter()
            .find(|e| e.key == name)
            .and_then(|e| key.open(&e.value_sealed).ok())
    };
    let password = if reveal {
        var(kind.password_var).unwrap_or_default()
    } else {
        "••••".to_string()
    };
    let (host, port) = at.unwrap_or_else(|| (app.slug.clone(), kind.port));
    let url = kind.url_at(&host, port, &password);
    // An adopted Postgres keeps its own user and database.
    if kind.kind != "postgres" {
        return Ok(Some(url));
    }
    let user = var("POSTGRES_USER").unwrap_or_else(|| "postgres".into());
    let db = var("POSTGRES_DB").unwrap_or_else(|| user.clone());
    Ok(Some(format!(
        "postgres://{user}:{password}@{host}:{port}/{db}"
    )))
}

/// An app's Overview; with a notice, it says why an action did not happen.
///
/// # Errors
/// Not found, database or template failure.
pub async fn overview(
    ctx: &AppContext,
    v: &Views,
    slug: &str,
    reveal: bool,
    notice: Option<&str>,
) -> Result<Response> {
    overview_typed(ctx, v, slug, reveal, notice, None).await
}

/// The Overview with the public port the Admin typed kept in its field.
///
/// # Errors
/// Not found, database or template failure.
pub async fn overview_typed(
    ctx: &AppContext,
    v: &Views,
    slug: &str,
    reveal: bool,
    notice: Option<&str>,
    typed_port: Option<&str>,
) -> Result<Response> {
    let ctx = ctx.clone();
    let (app, mut data) = page(&ctx, slug, "overview").await?;
    data["connection"] = serde_json::json!(connection(&ctx, &app, reveal).await?);
    data["revealed"] = serde_json::json!(reveal);
    let deps = crate::deploy::Deps::from_ctx(&ctx)?;
    let server = crate::deploy::Deps::server_of(&ctx.db, &app).await?;
    // Its server answers at its sslip host and published ports.
    let public_ip = crate::proxy::public_ip(&deps.settings, server.as_ref());
    // Its name under the server's base domain, else its sslip host.
    let address = match crate::proxy::base_domain(&deps.settings, server.as_ref()) {
        Some(base) if app.tunnel_token.is_none() => Some(format!("https://{}.{base}", app.slug)),
        _ => public_ip.map(|ip| format!("http://{}", sslip_host(Some(&app.slug), ip))),
    };
    data["routes"] = serde_json::json!(crate::routing::extra_routes(&app)
        .into_iter()
        .map(|r| format!("{}{}", r.host, r.path.unwrap_or_default()))
        .collect::<Vec<_>>());
    if let Some(kind) = crate::models::databases::find(&app.kind) {
        data["public_port"] = serde_json::json!({
            "open": app.public_port,
            "suggested": typed_port.map_or_else(|| kind.port.to_string(), str::to_string),
            "address": app.public_port.zip(public_ip).map(|(p, ip)| format!("{ip}:{p}")),
        });
    }
    let status = crate::status::states_everywhere(&deps, std::slice::from_ref(&app))
        .await?
        .remove(&app.id);
    let accents: Vec<serde_json::Value> = status
        .iter()
        .filter(|s| s.deploying.is_some() || s.state == crate::status::AppState::Down)
        .map(|s| serde_json::json!({"app": app, "project": data["project"]["name"], "status": s, "here": true}))
        .collect();
    // Start, Stop and Restart in the header, once a container was
    // deployed; "Deploying…" or "Restarting…" instead while one runs.
    data["busy"] = serde_json::json!(crate::runtime::busy(&ctx.db, &app).await?);
    data["runtime_failure"] = serde_json::json!(crate::runtime::last_failure(app.id));
    let containers = app.role() != crate::models::apps::Role::Job
        && !crate::runtime::is_service(&ctx.db, &app).await?;
    if let Some(s) = status.as_ref().filter(|_| containers) {
        match s.state {
            crate::status::AppState::Up => data["running"] = serde_json::json!(true),
            crate::status::AppState::Down => data["running"] = serde_json::json!(false),
            _ => {}
        }
    }
    data["address"] = serde_json::json!(address);
    data["status"] = serde_json::json!(status);
    data["down_by_cause"] = serde_json::json!(crate::status::down_by_cause(&accents));
    data["accents"] = serde_json::json!(accents);
    let now = chrono::Utc::now().timestamp();
    let mut gauges = crate::metrics::gauges(&ctx.db, Some(app.id), now, None).await?;
    // Each limit sits in its chart's caption.
    let (cpus, mem) = crate::deploy::limits(&app);
    for g in &mut gauges {
        #[allow(clippy::cast_precision_loss)]
        let limit = match g.label {
            "CPU" => cpus.map(|n| format!("{} CPU", n as f64 / 1e9)),
            "Memory" => mem.map(crate::metrics::memory),
            _ => None,
        };
        if let Some(l) = limit {
            g.caption = format!("{} · limit {l}", g.caption);
        }
    }
    data["gauges"] = serde_json::json!(gauges);
    let metric_alerts: Vec<_> = crate::alerts::open(&ctx.db)
        .await?
        .into_iter()
        .filter(|a| a.app_id == Some(app.id))
        .collect();
    data["metric_alerts"] = serde_json::json!(metric_alerts);
    data["here"] = serde_json::json!(true);
    data["notice"] = serde_json::json!(notice);
    if app.role() == Role::Job {
        data["job"] = job_data(&ctx, &app).await?;
    }
    // A component that runs another's image has none of its own to show.
    if let Some(id) = app.image_from {
        let source = apps::Entity::find_by_id(id).one(&ctx.db).await?;
        data["image_source"] = serde_json::json!(
            source.map(|s| serde_json::json!({"slug": s.slug, "image": s.image}))
        );
    }
    format::render().view(v, "apps/show.html", data)
}

/// A job's schedule in words, its next run, its source, and its last 50
/// runs.
async fn job_data(ctx: &AppContext, app: &apps::Model) -> Result<serde_json::Value> {
    let schedule = app.schedule.as_deref();
    let source = match app.image_from {
        Some(id) => apps::Entity::find_by_id(id).one(&ctx.db).await?,
        None => None,
    };
    let runs = super::deployments::recent(&ctx.db, app.id).await?;
    Ok(serde_json::json!({
        "schedule": schedule,
        "words": schedule.and_then(crate::schedule::describe),
        "next": schedule
            .and_then(|s| crate::schedule::next_after(s, chrono::Utc::now()))
            .map(|t| t.format("%Y-%m-%d %H:%M").to_string()),
        "source": source.map(|s| s.slug),
        "runs": super::deployments::history_rows(&runs),
    }))
}

async fn environment(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let (app, mut data) = page(&ctx, &slug, "environment").await?;
    data["env"] = serde_json::json!(EnvEditor::of(env_rows(&ctx, &app).await?));
    data["env_base"] = serde_json::json!(format!("/apps/{}", app.slug));
    data["env_role"] = serde_json::json!(role_for(app.admin_only()));
    format::render().view(&v, "apps/environment.html", data)
}

/// The least role a template's `can()` asks for to show a control: "admin"
/// when the server would refuse anyone else, because a component runs an
/// admin's Compose file as written.
pub(super) fn role_for(admin_only: bool) -> &'static str {
    if admin_only {
        "admin"
    } else {
        "developer"
    }
}

/// A fresh webhook secret: 256 bits from two random UUIDs, as hex.
pub(super) fn new_secret() -> String {
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// Give a git app what it needs to clone and to be pushed to: a deploy key
/// when its URL is SSH and it has none, and a webhook secret when it has
/// none (or always, with `rotate`). Returns the new secret, if any.
pub(crate) async fn git_credentials(
    ctx: &AppContext,
    app: &apps::Model,
    rotate: bool,
) -> Result<Option<String>> {
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let mut row = apps::ActiveModel {
        id: sea_orm::ActiveValue::Unchanged(app.id),
        ..Default::default()
    };
    let mut changed = false;
    let needs = app.git_url.as_deref().is_some_and(apps::needs_key);
    if needs && app.deploy_key.is_none() {
        let builder = ctx
            .shared_store
            .get::<std::sync::Arc<dyn crate::builder::Builder>>()
            .ok_or_else(|| Error::string("builder missing"))?;
        let (private, public) = builder.keygen(&format!("roolify-{}", app.slug)).await?;
        row.deploy_key = sea_orm::ActiveValue::Set(Some(key.seal(&private)));
        row.deploy_key_pub = sea_orm::ActiveValue::Set(Some(public));
        changed = true;
    }
    let mut secret = None;
    if rotate || app.webhook_secret.is_none() {
        let s = new_secret();
        row.webhook_secret = sea_orm::ActiveValue::Set(Some(key.seal(&s)));
        secret = Some(s);
        changed = true;
    }
    if changed {
        row.update(&ctx.db).await?;
    }
    Ok(secret)
}

/// Where a Git host should send pushes for `slug`.
fn hook_url(settings: &Settings, slug: &str) -> String {
    match (&settings.panel_domain, settings.public_ip) {
        (Some(d), _) => format!("https://{d}/hooks/{slug}"),
        (None, Some(ip)) => format!("http://{}/hooks/{slug}", sslip_host(None, ip)),
        (None, None) => format!("/hooks/{slug}"),
    }
}

#[allow(clippy::too_many_arguments)]
async fn settings_view(
    ctx: &AppContext,
    v: &Views,
    app: &apps::Model,
    form: &AppForm,
    errors: &FormErrors,
    status: StatusCode,
    extra: serde_json::Value,
) -> Result<Response> {
    let mut data = frame(ctx, app, "settings").await?;
    data["projects"] = serde_json::json!(super::projects::options(ctx, app.project_id).await?);
    data["fields"] = fields(form, errors);
    data["component"] = component_data(
        ctx,
        form,
        errors,
        app.group_id.unwrap_or_default(),
        Some(app.id),
    )
    .await?;
    data["git"] = serde_json::json!(app.is_git());
    data["compose"] = serde_json::json!(app.kind == "compose");
    data["compose_text"] = serde_json::json!(form.compose);
    data["compose_error"] = serde_json::json!(errors.get("compose"));
    data["hook_url"] = serde_json::json!(hook_url(&settings(ctx)?, &app.slug));
    data["routing"] = routing_data(app, None, &FormErrors::new());
    data["tunnel"] = tunnel_data(ctx, app).await;
    if app.is_git() {
        data["build"] = build_data(ctx, app, None, None).await?;
        data["build_settings"] = build_settings_data(ctx, app, None, &FormErrors::new())?;
    }
    let volumes = crate::models::app_volumes::for_app(&ctx.db, app.id).await?;
    data["volumes"] = serde_json::json!(volumes
        .iter()
        .map(|v| serde_json::json!({
            "name": v.name, "mount_path": v.mount_path,
            "docker": crate::models::app_volumes::docker_name(&app.slug, &v.name),
        }))
        .collect::<Vec<_>>());
    data["files"] =
        serde_json::json!(crate::models::component_files::for_app(&ctx.db, app.id).await?);
    // A Compose file declares its own volumes; Roolify does not see them.
    if app.kind != "compose" && (app.kind != "app" || !volumes.is_empty()) {
        data["backups"] = super::backups::section(ctx, Some(app.id)).await?;
    }
    if crate::backup::DUMPED.contains(&app.kind.as_str()) {
        let list: Vec<_> = crate::dump_import::recent(ctx, app.id)
            .await?
            .into_iter()
            .map(|i| {
                serde_json::json!({
                    "id": i.id, "source": i.source, "status": i.status, "log": i.log,
                    "at": i.created_at.format("%Y-%m-%d %H:%M").to_string(),
                })
            })
            .collect();
        data["imports"] = serde_json::json!({ "list": list });
    }
    let server = crate::deploy::Deps::server_of(&ctx.db, app).await?;
    data["runs"] = serde_json::json!({
        "server": server.map(|s| serde_json::json!({"name": s.name, "host": s.host})),
        "servers": crate::models::servers::choices(
            &ctx.db,
            Some(&app.server_id.map(|s| s.to_string()).unwrap_or_default()),
            None,
        )
        .await?,
        "movable": app.current_deployment_id.is_none(),
    });
    // Moving an App that runs an admin's Compose file is for admins (move_app).
    data["move_role"] = serde_json::json!(role_for(match app.group_id {
        Some(g) => crate::models::groups::admin_only(&ctx.db, g).await?,
        None => app.admin_only(),
    }));
    if let serde_json::Value::Object(extra) = extra {
        for (k, v) in extra {
            data[k] = v;
        }
    }
    let html = format::render().view(v, "apps/settings.html", data)?;
    Ok((status, html).into_response())
}

/// An app's Settings page with a notice from the backups section.
///
/// # Errors
/// Database or template failure.
pub async fn settings_page(
    ctx: &AppContext,
    v: &Views,
    app: &apps::Model,
    notice: Option<&str>,
) -> Result<Response> {
    settings_view(
        ctx,
        v,
        app,
        &app.form(),
        &FormErrors::new(),
        StatusCode::UNPROCESSABLE_ENTITY,
        serde_json::json!({"backup_notice": notice}),
    )
    .await
}

async fn app_settings(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    settings_view(
        &ctx,
        &v,
        &app,
        &app.form(),
        &FormErrors::new(),
        StatusCode::OK,
        serde_json::json!({}),
    )
    .await
}

/// Save an edit. A new domain reaches Caddy now; the rest applies on the
/// next deploy.
async fn update(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Member(me): Member,
    headers: axum::http::HeaderMap,
    Form(form): Form<AppForm>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if let Some(r) = super::session::locked(me.role(), &app) {
        return Ok(r);
    }
    let settings = settings(&ctx)?;
    let screen = me.role() < users::Role::Admin;
    // The source never changes on edit, and the form does not post it: an
    // error page must show the same source fields as the stored component.
    let form = AppForm {
        source: app.form().source,
        ..form
    };
    match form
        .validate_edit(
            &ctx.db,
            &crate::routing::Reserved::load(&ctx.db, &settings).await?,
            &app,
            screen,
        )
        .await
    {
        Ok(row) => {
            let saved = row.update(&ctx.db).await?;
            if saved.is_git() {
                git_credentials(&ctx, &saved, false).await?;
            }
            if saved.domain != app.domain {
                follow_address(&ctx, &app, &saved, &settings).await?;
            }
            if saved.domain != app.domain || saved.domains != app.domains || saved.role != app.role
            {
                // The Caddy of the server it runs on.
                crate::deploy::Deps::from_ctx(&ctx)?
                    .for_app(&saved)
                    .await?
                    .sync_proxy(&ctx.db)
                    .await?;
            }
            let notices = apps::routing_notices(&app, &saved);
            if !notices.is_empty() {
                return settings_view(
                    &ctx,
                    &v,
                    &saved,
                    &saved.form(),
                    &FormErrors::new(),
                    StatusCode::OK,
                    serde_json::json!({"routing_notices": notices}),
                )
                .await;
            }
            super::navigate(&headers, &format!("/apps/{}/settings", app.slug))
        }
        Err(Ok(errors)) => {
            settings_view(
                &ctx,
                &v,
                &app,
                &form,
                &errors,
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({}),
            )
            .await
        }
        Err(Err(db)) => Err(db.into()),
    }
}

/// The Routing card: what is saved, or what was typed when it was refused.
/// Neither the password nor the key ever comes back.
fn routing_data(
    app: &apps::Model,
    typed: Option<&RoutingForm>,
    errors: &FormErrors,
) -> serde_json::Value {
    let (redirect, auth_user, tls_cert) = typed.map_or_else(
        || {
            (
                app.domain_redirect.clone().unwrap_or_default(),
                app.basic_auth_user.clone().unwrap_or_default(),
                app.tls_cert.clone().unwrap_or_default(),
            )
        },
        |f| {
            // A key pasted into the wrong field is never echoed back.
            let cert = if f.tls_cert.contains("PRIVATE KEY") {
                String::new()
            } else {
                f.tls_cert.clone()
            };
            (f.redirect.clone(), f.auth_user.clone(), cert)
        },
    );
    let expires = app
        .tls_not_after
        .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
        .map(|t| t.format("%Y-%m-%d").to_string());
    serde_json::json!({
        "shown": app.role() == Role::Public,
        "redirect": redirect,
        "auth_user": auth_user,
        "has_password": app.basic_auth_hash.is_some(),
        "tls_cert": tls_cert,
        "has_key": app.tls_key.is_some(),
        "expires": expires,
        "errors": errors,
    })
}

/// A form of the Settings tab on a page of its own (`apps/_form.html`),
/// which the tab opens in the drawer.
pub(crate) async fn form_page(
    ctx: &AppContext,
    v: &Views,
    app: &apps::Model,
    view: &str,
    extra: serde_json::Value,
    status: StatusCode,
) -> Result<Response> {
    let mut data = frame(ctx, app, "settings").await?;
    if let serde_json::Value::Object(extra) = extra {
        for (k, val) in extra {
            data[k] = val;
        }
    }
    let html = format::render().view(v, view, data)?;
    Ok((status, html).into_response())
}

async fn routing_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if app.role() != Role::Public {
        return Err(Error::NotFound);
    }
    let routing = routing_data(&app, None, &FormErrors::new());
    form_page(
        &ctx,
        &v,
        &app,
        ROUTING,
        serde_json::json!({"routing": routing}),
        StatusCode::OK,
    )
    .await
}

async fn volume_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    let blank = serde_json::json!({"volume_name": "", "volume_path": ""});
    form_page(&ctx, &v, &app, NEW_VOLUME, blank, StatusCode::OK).await
}

async fn file_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path((slug, id)): Path<(String, i64)>,
) -> Result<Response> {
    use crate::models::component_files;
    let app = app_or_404(&ctx, &slug).await?;
    let file = component_files::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .filter(|f| f.app_id == app.id)
        .ok_or(Error::NotFound)?;
    form_page(
        &ctx,
        &v,
        &app,
        FILE,
        serde_json::json!({"file": file}),
        StatusCode::OK,
    )
    .await
}

const ROUTING: &str = "apps/routing.html";
const NEW_VOLUME: &str = "apps/volume_new.html";
const FILE: &str = "apps/file.html";

/// Save the Routing card and give Caddy the new routes now.
async fn routing(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    headers: axum::http::HeaderMap,
    Form(form): Form<RoutingForm>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    if app.role() != Role::Public {
        return Err(Error::NotFound);
    }
    let settings = settings(&ctx)?;
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let now = chrono::Utc::now().timestamp();
    match form
        .check(
            &ctx.db,
            &app,
            &crate::routing::Reserved::load(&ctx.db, &settings).await?,
            &key,
            now,
        )
        .await
    {
        Ok(row) => {
            row.update(&ctx.db).await?;
            // The Caddy of the server it runs on.
            crate::deploy::Deps::from_ctx(&ctx)?
                .for_app(&app)
                .await?
                .sync_proxy(&ctx.db)
                .await?;
            super::navigate(&headers, &format!("/apps/{}/settings#routing", app.slug))
        }
        Err(Ok(errors)) => {
            let routing = routing_data(&app, Some(&form), &errors);
            form_page(
                &ctx,
                &v,
                &app,
                ROUTING,
                serde_json::json!({"routing": routing}),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(Err(db)) => Err(db.into()),
    }
}

/// The Build card and drawer: as saved, or as typed when refused. Secret
/// values are never sent back, typed or saved: only their names.
fn build_settings_data(
    ctx: &AppContext,
    app: &apps::Model,
    typed: Option<&apps::BuildForm>,
    errors: &FormErrors,
) -> Result<serde_json::Value> {
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let saved = |v: &Option<String>| v.clone().unwrap_or_default();
    let args = typed.map_or_else(|| saved(&app.build_args), |f| f.build_args.clone());
    let arg_names: Vec<String> = apps::var_lines(&args)
        .unwrap_or_default()
        .into_iter()
        .map(|(k, _)| k)
        .collect();
    Ok(serde_json::json!({
        "dir": typed.map_or_else(|| saved(&app.build_dir), |f| f.build_dir.clone()),
        "dockerfile": typed.map_or_else(|| saved(&app.dockerfile), |f| f.dockerfile.clone()),
        "args": args,
        "arg_names": arg_names,
        "secret_names": app.build_secret_names(&key),
        "errors": errors,
    }))
}

const BUILD_SETTINGS: &str = "apps/build.html";

/// A Git component's build settings, in the drawer from its Settings tab.
async fn build_settings_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if !app.is_git() {
        return Err(Error::NotFound);
    }
    let settings = build_settings_data(&ctx, &app, None, &FormErrors::new())?;
    form_page(
        &ctx,
        &v,
        &app,
        BUILD_SETTINGS,
        serde_json::json!({ "build_settings": settings }),
        StatusCode::OK,
    )
    .await
}

/// Save a Git component's build settings. Apply on the next deploy.
async fn build_settings(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    headers: axum::http::HeaderMap,
    Form(form): Form<apps::BuildForm>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if !app.is_git() {
        return Err(Error::NotFound);
    }
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    match app.set_build(&ctx.db, &key, &form).await {
        Ok(_) => super::navigate(&headers, &format!("/apps/{}/settings#build", app.slug)),
        Err(Ok(errors)) => {
            let settings = build_settings_data(&ctx, &app, Some(&form), &errors)?;
            form_page(
                &ctx,
                &v,
                &app,
                BUILD_SETTINGS,
                serde_json::json!({ "build_settings": settings }),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(Err(db)) => Err(db.into()),
    }
}

#[derive(Debug, Deserialize)]
struct ServerForm {
    /// A server's id, or empty for the panel host.
    #[serde(default)]
    server: String,
}

/// Run a component on another server, before its first deploy.
async fn set_server(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    headers: axum::http::HeaderMap,
    Form(form): Form<ServerForm>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    let picked = crate::models::servers::pick(&ctx.db, Some(&form.server), 0).await?;
    let placed = match picked {
        Ok(server) => crate::models::servers::place(&ctx.db, &app, server).await?,
        Err(why) => Err(why),
    };
    match placed {
        Ok(()) => super::navigate(&headers, &format!("/apps/{}/settings#server", app.slug)),
        Err(why) => {
            settings_view(
                &ctx,
                &v,
                &app,
                &app.form(),
                &FormErrors::new(),
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({"place_error": why}),
            )
            .await
        }
    }
}

#[derive(Debug, Deserialize)]
struct BuildServerForm {
    #[serde(default)]
    server_id: String,
    #[serde(default)]
    build_image: String,
}

/// The Build server card: the servers to pick from and the repository,
/// as saved or as typed when refused.
async fn build_data(
    ctx: &AppContext,
    app: &apps::Model,
    typed: Option<&BuildServerForm>,
    error: Option<&str>,
) -> Result<serde_json::Value> {
    let picked = typed.map_or(app.build_server_id, |f| f.server_id.trim().parse().ok());
    let servers: Vec<_> = crate::models::servers::all(&ctx.db)
        .await?
        .into_iter()
        .map(|s| serde_json::json!({"id": s.id, "name": s.name, "selected": Some(s.id) == picked}))
        .collect();
    let image = typed.map_or_else(
        || app.build_image.clone().unwrap_or_default(),
        |f| f.build_image.clone(),
    );
    Ok(serde_json::json!({"servers": servers, "image": image, "error": error}))
}

const BUILD_SERVER: &str = "apps/build_server.html";

/// Where a Git component builds, opened in the drawer from its Settings tab.
async fn build_server_form(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if !app.is_git() {
        return Err(Error::NotFound);
    }
    let build = build_data(&ctx, &app, None, None).await?;
    form_page(
        &ctx,
        &v,
        &app,
        BUILD_SERVER,
        serde_json::json!({ "build": build }),
        StatusCode::OK,
    )
    .await
}

/// Save where a Git component builds. Applies on the next deploy.
async fn build_server(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    headers: axum::http::HeaderMap,
    Form(form): Form<BuildServerForm>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if !app.is_git() {
        return Err(Error::NotFound);
    }
    let server_id = match form.server_id.trim() {
        "" => Ok(None),
        id => id
            .parse()
            .map(Some)
            .map_err(|_| "Pick one of the servers.".to_string()),
    };
    let saved = match server_id {
        Ok(id) => app.set_build_server(&ctx.db, id, &form.build_image).await?,
        Err(e) => Err(e),
    };
    match saved {
        Ok(_) => super::navigate(
            &headers,
            &format!("/apps/{}/settings#build-server", app.slug),
        ),
        Err(why) => {
            let build = build_data(&ctx, &app, Some(&form), Some(&why)).await?;
            form_page(
                &ctx,
                &v,
                &app,
                BUILD_SERVER,
                serde_json::json!({ "build": build }),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

/// App variables that held the component's old address now hold the new
/// one: a template's URL variables follow a domain change.
pub(crate) async fn follow_address(
    ctx: &AppContext,
    before: &apps::Model,
    after: &apps::Model,
    settings: &Settings,
) -> Result<()> {
    let server = crate::deploy::Deps::server_of(&ctx.db, after).await?;
    let (Some(g), Some(old), Some(new)) = (
        after.group_id,
        crate::proxy::app_url(before, settings, server.as_ref()),
        crate::proxy::app_url(after, settings, server.as_ref()),
    ) else {
        return Ok(());
    };
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    for v in crate::models::groups::env(&ctx.db, g).await? {
        if key.open(&v.value_sealed).ok().as_deref() == Some(old.as_str()) {
            crate::models::groups::env_upsert(&ctx.db, g, &v.key, key.seal(&new)).await?;
        }
    }
    Ok(())
}

/// Replace the webhook secret and show the new one, this once.
async fn rotate_secret(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    if !app.is_git() {
        return Err(Error::NotFound);
    }
    let secret = git_credentials(&ctx, &app, true).await?;
    let app = app_or_404(&ctx, &slug).await?;
    let mut res = settings_view(
        &ctx,
        &v,
        &app,
        &app.form(),
        &FormErrors::new(),
        StatusCode::OK,
        serde_json::json!({"new_secret": secret}),
    )
    .await?;
    // The page carries the secret: keep it out of every cache.
    res.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(res)
}

#[derive(Deserialize)]
pub struct VolumeForm {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub mount_path: String,
}

/// Add a volume. It mounts on the next deploy.
#[derive(Debug, Deserialize)]
struct FileForm {
    #[serde(default)]
    content: String,
}

/// Replace a config file's content; it is written on the next deploy.
async fn save_file(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    Path((slug, id)): Path<(String, i64)>,
    headers: axum::http::HeaderMap,
    Form(form): Form<FileForm>,
) -> Result<Response> {
    use crate::models::component_files;
    let app = app_or_404(&ctx, &slug).await?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    let file = component_files::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
        .filter(|f| f.app_id == app.id)
        .ok_or(Error::NotFound)?;
    let mut row: component_files::ActiveModel = file.into();
    row.content = sea_orm::ActiveValue::Set(form.content.replace("\r\n", "\n"));
    row.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
    row.update(&ctx.db).await?;
    super::navigate(&headers, &format!("/apps/{}/settings#files", app.slug))
}

async fn add_volume(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    headers: axum::http::HeaderMap,
    Form(form): Form<VolumeForm>,
) -> Result<Response> {
    use crate::models::app_volumes;
    let app = app_or_404(&ctx, &slug).await?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    let (name, path) = (form.name.trim(), form.mount_path.trim());
    let error = if let Err(e) = app_volumes::validate_name(name) {
        Some(e.to_string())
    } else if let Err(e) = app_volumes::validate_mount(path) {
        Some(e.to_string())
    } else if let Some(v) = app_volumes::for_app(&ctx.db, app.id)
        .await?
        .into_iter()
        .find(|v| v.name == name || v.mount_path == path)
    {
        if v.name == name {
            Some(format!("{name} is already a volume of {}.", app.slug))
        } else {
            Some(format!("{path} is already mounted."))
        }
    } else {
        None
    };
    if let Some(error) = error {
        return form_page(
            &ctx,
            &v,
            &app,
            NEW_VOLUME,
            serde_json::json!({"volume_error": error, "volume_name": name, "volume_path": path}),
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    crate::models::_entities::app_volumes::ActiveModel {
        app_id: sea_orm::ActiveValue::Set(app.id),
        name: sea_orm::ActiveValue::Set(name.to_string()),
        mount_path: sea_orm::ActiveValue::Set(path.to_string()),
        ..Default::default()
    }
    .insert(&ctx.db)
    .await?;
    super::navigate(&headers, &format!("/apps/{}/settings", app.slug))
}

/// Stop mounting a volume. Its data stays in Docker.
async fn remove_volume(
    State(ctx): State<AppContext>,
    member: super::session::Member,
    Path((slug, name)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
) -> Result<Response> {
    use crate::models::app_volumes::{Column, Entity};
    use sea_orm::{ColumnTrait, QueryFilter};
    let app = app_or_404(&ctx, &slug).await?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    Entity::delete_many()
        .filter(Column::AppId.eq(app.id))
        .filter(Column::Name.eq(name))
        .exec(&ctx.db)
        .await?;
    super::navigate(&headers, &format!("/apps/{}/settings", app.slug))
}

/// The variables card as posted, from one of its two views: the list sends
/// one variable to write or to remove, the editor its text and the keys it
/// showed when it opened.
#[derive(Deserialize)]
pub struct EnvForm {
    #[serde(default)]
    text: String,
    #[serde(default)]
    known: String,
    key: Option<String>,
    #[serde(default)]
    value: String,
    remove: Option<String>,
}

impl EnvForm {
    fn is_text(&self) -> bool {
        self.key.is_none() && self.remove.is_none()
    }

    /// What saving it does, against the `saved` variables.
    ///
    /// # Errors
    /// Why it is refused, in words for the reader.
    pub fn edit(&self, saved: &[EnvRow]) -> std::result::Result<env_vars::Edit, String> {
        let saved: Vec<String> = saved.iter().map(|r| r.key.clone()).collect();
        if let Some(key) = &self.remove {
            let remove = saved.into_iter().filter(|k| k == key).collect();
            return Ok(env_vars::Edit {
                remove,
                ..Default::default()
            });
        }
        let Some(key) = &self.key else {
            return env_vars::edit(&self.text, &self.known, &saved);
        };
        let key = key.trim().to_string();
        // An adopted container may have brought a name this form refuses.
        if !saved.contains(&key) {
            env_vars::validate_key(&key).map_err(|e| e.to_string())?;
        }
        // Browsers send textarea line breaks as CRLF; store what was typed.
        let value = self.value.replace("\r\n", "\n");
        Ok(env_vars::Edit {
            set: vec![(key, value)],
            ..Default::default()
        })
    }
}

/// A saved variable as the card shows it: never its value.
#[derive(serde::Serialize)]
pub struct EnvRow {
    key: String,
    updated_at: String,
}

impl EnvRow {
    #[must_use]
    pub fn new(key: String, updated_at: &sea_orm::prelude::DateTimeWithTimeZone) -> Self {
        Self {
            key,
            updated_at: updated_at.format("%Y-%m-%d %H:%M").to_string(),
        }
    }
}

/// The variables card as the page shows it: a list and a text editor of the
/// same variables, one of them open.
#[derive(serde::Serialize)]
pub struct EnvEditor {
    rows: Vec<EnvRow>,
    /// Whether the text editor is the open view.
    is_text: bool,
    text: String,
    known: String,
    /// The variable the list's form was sent with, when it was refused.
    key: String,
    value: String,
    error: Option<String>,
    notice: Option<String>,
}

impl EnvEditor {
    /// The saved variables. The values never leave the server.
    #[must_use]
    pub fn of(rows: Vec<EnvRow>) -> Self {
        let keys: Vec<String> = rows.iter().map(|r| r.key.clone()).collect();
        Self {
            rows,
            is_text: false,
            text: env_vars::as_text(&keys),
            known: keys.join("\n"),
            key: String::new(),
            value: String::new(),
            error: None,
            notice: None,
        }
    }

    /// Refused: what was typed stays, so it can be corrected.
    #[must_use]
    pub fn refused(rows: Vec<EnvRow>, form: EnvForm, why: String) -> Self {
        let mut card = Self::of(rows);
        card.is_text = form.is_text();
        card.error = Some(why);
        if card.is_text {
            card.text = form.text;
            card.known = form.known;
        } else {
            card.key = form.key.unwrap_or_default();
            card.value = form.value;
        }
        card
    }

    /// Saved: which variables changed, by name.
    #[must_use]
    pub fn saved(rows: Vec<EnvRow>, form: &EnvForm, edit: &env_vars::Edit) -> Self {
        let set: Vec<&str> = edit.set.iter().map(|(k, _)| k.as_str()).collect();
        let mut said = Vec::new();
        if !set.is_empty() {
            said.push(format!("Saved {}.", set.join(", ")));
        }
        if !edit.remove.is_empty() {
            said.push(format!("Removed {}.", edit.remove.join(", ")));
        }
        said.push(if said.is_empty() {
            "Nothing changed.".into()
        } else {
            "Applies on the next deploy.".into()
        });
        Self {
            is_text: form.is_text(),
            notice: Some(said.join(" ")),
            ..Self::of(rows)
        }
    }

    #[must_use]
    pub fn status(&self) -> StatusCode {
        if self.error.is_some() {
            StatusCode::UNPROCESSABLE_ENTITY
        } else {
            StatusCode::OK
        }
    }
}

async fn env_rows(ctx: &AppContext, app: &apps::Model) -> Result<Vec<EnvRow>> {
    let env = env_vars::for_app(&ctx.db, app.id).await?;
    Ok(env
        .into_iter()
        .map(|e| EnvRow::new(e.key, &e.updated_at))
        .collect())
}

async fn env_save(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    member: Member,
    Form(form): Form<EnvForm>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    if app.admin_only() {
        if let Err(r) = member.require(users::Role::Admin) {
            return Ok(r);
        }
    }
    let rows = env_rows(&ctx, &app).await?;
    let env = match form.edit(&rows) {
        Err(why) => EnvEditor::refused(rows, form, why),
        Ok(edit) => {
            let secret = ctx
                .shared_store
                .get::<SecretKey>()
                .ok_or_else(|| Error::string("secret key missing"))?;
            for (key, value) in &edit.set {
                env_vars::upsert(&ctx.db, app.id, key, secret.seal(value)).await?;
            }
            for key in &edit.remove {
                env_vars::remove(&ctx.db, app.id, key).await?;
            }
            EnvEditor::saved(env_rows(&ctx, &app).await?, &form, &edit)
        }
    };
    let html = format::render().view(
        &v,
        "apps/_env_list.html",
        data!({"app": app, "env": env, "env_base": format!("/apps/{}", app.slug), "env_role": role_for(app.admin_only())}),
    )?;
    Ok((env.status(), html).into_response())
}

/// The Cloudflare Tunnel card. The token never comes back. While the
/// tunnel is on, `running` says whether `cloudflared` is up and `restarts`
/// how often Docker restarted it: it exits when Cloudflare refuses the
/// token, so a running container is not proof it connected.
async fn tunnel_data(ctx: &AppContext, app: &apps::Model) -> serde_json::Value {
    let name = crate::tunnel::container_name(&app.slug);
    let engine = ctx
        .shared_store
        .get::<std::sync::Arc<dyn crate::engine::Engine>>();
    let (running, restarts) = match (&app.tunnel_token, engine) {
        (Some(_), Some(e)) => (
            e.is_running(&name).await.unwrap_or(false),
            e.restarts(&name).await.unwrap_or(0),
        ),
        _ => (true, 0),
    };
    serde_json::json!({
        "on": app.tunnel_token.is_some(),
        "running": running,
        "restarts": restarts,
        "container": name,
        "service": format!("http://{}:{}", crate::boot::CADDY_NAME, crate::proxy::TUNNEL_PORT),
    })
}

#[derive(Deserialize)]
pub struct TunnelForm {
    #[serde(default)]
    pub token: String,
}

/// Why `app` cannot have a tunnel with `pasted`, or the token to use.
async fn tunnel_token(
    ctx: &AppContext,
    app: &apps::Model,
    pasted: &str,
) -> Result<Result<String, &'static str>> {
    if app.domain.is_none() {
        return Ok(Err(
            "Set a domain first: Cloudflare sends it to the tunnel.",
        ));
    }
    if crate::advanced::parse(app.advanced.as_deref().unwrap_or_default())
        .is_ok_and(|a| !a.ports.is_empty())
    {
        return Ok(Err(
            "Remove the ports in Advanced first: they go around the tunnel.",
        ));
    }
    if app.domains.is_some() {
        return Ok(Err(
            "Remove More domains first: the tunnel carries only the main domain.",
        ));
    }
    let group = match app.group_id {
        Some(g) => {
            crate::models::groups::Entity::find_by_id(g)
                .one(&ctx.db)
                .await?
        }
        None => None,
    };
    if group.as_ref().is_some_and(|g| g.preview_of.is_some()) {
        return Ok(Err(
            "A preview cannot have a tunnel: it would share its App's domain.",
        ));
    }
    // `cloudflared` and the tunnel port live on the panel host's Docker.
    if app.server_id.is_some() {
        return Ok(Err(
            "Cloudflare tunnels run on the panel host only; this service runs on a remote server.",
        ));
    }
    Ok(crate::tunnel::read_token(pasted))
}

/// Turn the Cloudflare Tunnel of a public component on, change its token,
/// or turn it off with an empty token. Admin only: it opens a way in.
/// Docker goes first; on failure nothing is saved, so the domain stays off
/// the public ports.
async fn tunnel(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    member: Member,
    headers: axum::http::HeaderMap,
    Form(form): Form<TunnelForm>,
) -> Result<Response> {
    use crate::tunnel;
    if let Err(r) = member.require(users::Role::Admin) {
        return Ok(r);
    }
    let app = app_or_404(&ctx, &slug).await?;
    if app.role() != Role::Public {
        return Err(Error::NotFound);
    }
    let key = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?;
    let engine = ctx
        .shared_store
        .get::<std::sync::Arc<dyn crate::engine::Engine>>()
        .ok_or_else(|| Error::string("engine missing"))?;
    let token = if form.token.trim().is_empty() {
        Ok(None)
    } else {
        tunnel_token(&ctx, &app, &form.token).await?.map(Some)
    };
    let token = match token {
        Ok(token) => {
            let old = app.tunnel_token.as_deref().and_then(|t| key.open(t).ok());
            tunnel::apply(engine.as_ref(), &app.slug, token.as_deref(), old.as_deref())
                .await
                .map(|()| token)
                .map_err(|e| {
                    tracing::warn!(app = %app.slug, error = %e, "could not change the tunnel");
                    "Docker could not change the tunnel; see the panel log."
                })
        }
        Err(why) => Err(why),
    };
    let token = match token {
        Ok(token) => token,
        Err(why) => {
            return settings_view(
                &ctx,
                &v,
                &app,
                &app.form(),
                &FormErrors::new(),
                StatusCode::UNPROCESSABLE_ENTITY,
                serde_json::json!({"tunnel_error": why}),
            )
            .await;
        }
    };
    apps::ActiveModel {
        id: sea_orm::ActiveValue::Unchanged(app.id),
        tunnel_token: sea_orm::ActiveValue::Set(token.map(|t| key.seal(&t))),
        ..Default::default()
    }
    .update(&ctx.db)
    .await?;
    // The Caddy of the server it runs on.
    crate::deploy::Deps::from_ctx(&ctx)?
        .for_app(&app)
        .await?
        .sync_proxy(&ctx.db)
        .await?;
    super::navigate(&headers, &format!("/apps/{}/settings#tunnel", app.slug))
}

#[derive(Deserialize)]
pub struct MoveForm {
    pub project_id: i64,
}

async fn move_app(
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
    member: Member,
    headers: axum::http::HeaderMap,
    Form(form): Form<MoveForm>,
) -> Result<Response> {
    let app = app_or_404(&ctx, &slug).await?;
    if let Some(r) = super::session::locked(member.0.role(), &app) {
        return Ok(r);
    }
    // The target environment's variables reach an admin's Compose file.
    let admin_only = match app.group_id {
        Some(g) => crate::models::groups::admin_only(&ctx.db, g).await?,
        None => app.admin_only(),
    };
    if admin_only {
        if let Err(r) = member.require(users::Role::Admin) {
            return Ok(r);
        }
    }
    let target = project_rows::Entity::find_by_id(form.project_id)
        .one(&ctx.db)
        .await?
        .ok_or_else(|| Error::BadRequest("Pick a project.".into()))?;
    // The whole App moves, into the target's first environment, so it
    // shows there and takes that environment's variables.
    let env = crate::models::environments::default_for(&ctx.db, target.id).await?;
    // Its previews move with it: they run with the App's environment.
    let mut groups = Vec::new();
    if let Some(group_id) = app.group_id {
        groups.push(group_id);
        groups.extend(
            crate::preview::of(&ctx.db, group_id)
                .await?
                .into_iter()
                .map(|p| p.id),
        );
    }
    let txn = ctx.db.begin().await?;
    crate::models::groups::Entity::update_many()
        .col_expr(
            crate::models::groups::Column::ProjectId,
            sea_orm::sea_query::Expr::value(target.id),
        )
        .col_expr(
            crate::models::groups::Column::EnvironmentId,
            sea_orm::sea_query::Expr::value(env.id),
        )
        .filter(crate::models::groups::Column::Id.is_in(groups.clone()))
        .exec(&txn)
        .await?;
    apps::Entity::update_many()
        .col_expr(
            apps::Column::ProjectId,
            sea_orm::sea_query::Expr::value(target.id),
        )
        .filter(if groups.is_empty() {
            apps::Column::Id.eq(app.id)
        } else {
            apps::Column::GroupId.is_in(groups)
        })
        .exec(&txn)
        .await?;
    txn.commit().await?;
    super::navigate(&headers, &format!("/apps/{}", app.slug))
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/apps/{slug}/project", post(move_app))
        .add("/apps", get(index))
        .add("/apps", post(create))
        .add("/apps/{slug}", get(show))
        .add("/apps/{slug}/environment", get(environment))
        .add("/apps/{slug}/reveal", post(reveal))
        .add("/apps/{slug}/settings", get(app_settings))
        .add("/apps/{slug}/settings", post(update))
        .add("/apps/{slug}/routing", get(routing_form))
        .add("/apps/{slug}/routing", post(routing))
        .add("/apps/{slug}/tunnel", post(tunnel))
        .add("/apps/{slug}/build", get(build_settings_form))
        .add("/apps/{slug}/build", post(build_settings))
        .add("/apps/{slug}/server", post(set_server))
        .add("/apps/{slug}/build-server", get(build_server_form))
        .add("/apps/{slug}/build-server", post(build_server))
        .add("/apps/{slug}/webhook-secret", post(rotate_secret))
        .add("/apps/{slug}/volumes", post(add_volume))
        .add("/apps/{slug}/volumes/new", get(volume_form))
        .add("/apps/{slug}/files/{id}", get(file_form))
        .add("/apps/{slug}/files/{id}", post(save_file))
        .add("/apps/{slug}/volumes/{name}/delete", post(remove_volume))
        .add("/apps/{slug}/env", post(env_save))
}
