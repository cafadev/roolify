//! The JSON API, for CI, scripts and the MCP endpoint: list apps and
//! components, trigger or cancel a deploy, read its status and logs, read
//! what a component prints and start, stop or restart it, set variables and
//! domains, and import a database dump. Every call needs `Authorization: Bearer <token>`; tokens are made
//! and revoked on Settings > API. A token acts with its own role capped by
//! its owner's: a viewer token, or any token of a Viewer, only reads.

use axum::{
    http::{header, HeaderMap, HeaderValue, StatusCode},
    Json,
};
use loco_rs::prelude::*;
use sea_orm::QueryOrder;
use serde_json::{json, Value};

use crate::{
    deploy,
    models::{
        _entities::{app_groups, apps, deployments},
        api_tokens, deployment_logs, env_vars,
        users::{self, Role},
    },
    secrets::SecretKey,
    settings::Settings,
    views::Views,
};

/// A JSON answer: its status and body. REST sends it as is; MCP turns it
/// into tool text.
pub type Reply = (StatusCode, Value);

/// What a viewer token hears when it tries to change something.
pub(crate) const READ_ONLY: &str = "this token can only read";

fn fail(status: StatusCode, msg: impl Into<String>) -> Reply {
    (status, json!({"error": msg.into()}))
}

fn send((status, body): Reply) -> Response {
    (status, Json(body)).into_response()
}

/// What the caller hears when a call breaks inside the panel.
pub(crate) const INTERNAL: &str = "internal error";

/// The answer to a call that returned an error rather than a status, for
/// REST and MCP alike. A refusal (`BadRequest`) keeps its words as a 400,
/// a record gone mid-call (`NotFound`) is a 404.
/// Anything else is the panel's own failure: its text can name tables,
/// paths or Docker and Caddy internals, so it goes to the log and the
/// caller gets [`INTERNAL`]. The log line carries the error only, never
/// the request, whose body can hold a variable's value.
pub fn answer(result: Result<Reply>) -> Reply {
    result.unwrap_or_else(|e| match e {
        Error::BadRequest(msg) => fail(StatusCode::BAD_REQUEST, msg),
        Error::NotFound => fail(StatusCode::NOT_FOUND, "not found"),
        e => {
            tracing::error!(error = %e, "api call failed");
            fail(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL)
        }
    })
}

/// The role the caller's token acts with, or the 401 (no token, or its
/// owner is gone) or 403 (a write by a viewer) to send back.
pub(crate) async fn authorized(
    ctx: &AppContext,
    headers: &HeaderMap,
    write: bool,
) -> std::result::Result<Role, Response> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    let Some(token) = token else {
        return Err(send(fail(
            StatusCode::UNAUTHORIZED,
            "send Authorization: Bearer <token>",
        )));
    };
    let unknown = || send(fail(StatusCode::UNAUTHORIZED, "unknown or revoked token"));
    // A token revoked mid-call fails the update; either way, no DB text.
    let Ok(Some(t)) = api_tokens::authenticate(&ctx.db, token).await else {
        return Err(unknown());
    };
    // A token whose owner is gone does nothing.
    let Ok(Some(owner)) = users::Entity::find_by_id(t.user_id.unwrap_or_default())
        .one(&ctx.db)
        .await
    else {
        return Err(unknown());
    };
    let role = t.effective_role(owner.role());
    if write && role < Role::Developer {
        return Err(send(fail(StatusCode::FORBIDDEN, READ_ONLY)));
    }
    Ok(role)
}

pub(crate) async fn apps_list(ctx: &AppContext) -> Result<Reply> {
    let rows: Vec<_> = apps::Entity::find()
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|a| {
            json!({
                "slug": a.slug, "kind": a.kind, "domain": a.domain,
                "current_deployment_id": a.current_deployment_id,
            })
        })
        .collect();
    Ok((StatusCode::OK, json!({"apps": rows})))
}

/// Every component, or those of the App `app`, with the App they are in.
pub(crate) async fn components(ctx: &AppContext, app: Option<&str>) -> Result<Reply> {
    let groups = app_groups::Entity::find().all(&ctx.db).await?;
    let mut q = apps::Entity::find().order_by_asc(apps::Column::Slug);
    if let Some(slug) = app {
        let Some(g) = groups.iter().find(|g| g.slug == slug) else {
            return Ok(fail(StatusCode::NOT_FOUND, "no such app"));
        };
        q = q.filter(apps::Column::GroupId.eq(g.id));
    }
    let rows: Vec<_> = q
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|c| {
            let app = groups
                .iter()
                .find(|g| Some(g.id) == c.group_id)
                .map(|g| g.slug.clone());
            json!({
                "slug": c.slug, "name": c.name, "app": app, "role": c.role().as_str(),
                "kind": c.kind, "image": c.image, "domain": c.domain, "port": c.port,
                "current_deployment_id": c.current_deployment_id,
            })
        })
        .collect();
    Ok((StatusCode::OK, json!({"components": rows})))
}

/// A 403 reply when `role` may not act on `c`: a database with an open
/// public port.
fn locked(role: Role, c: &crate::models::apps::Model) -> Option<Reply> {
    c.locked_for(role)
        .then(|| fail(StatusCode::FORBIDDEN, super::session::PUBLIC_PORT_OPEN))
}

pub(crate) async fn deploy(ctx: &AppContext, role: Role, slug: &str, all: bool) -> Result<Reply> {
    // A component slug wins, so CI calls made before Apps behave as
    // before; `?all=true` deploys the whole App that component is in.
    let component = crate::models::apps::Model::find_by_slug(&ctx.db, slug).await?;
    let group = match (&component, all) {
        (Some(c), true) => c.group_id,
        (None, _) => crate::models::groups::find_by_slug(&ctx.db, slug)
            .await?
            .map(|g| g.id),
        (Some(_), false) => None,
    };
    let reached = match group {
        Some(g) => crate::models::groups::components(&ctx.db, g).await?,
        None => component.iter().cloned().collect(),
    };
    if let Some(r) = reached.iter().find_map(|c| locked(role, c)) {
        return Ok(r);
    }
    if let Some(g) = group {
        let (id, rows) = deploy::enqueue_group(ctx, g).await?;
        return Ok((
            StatusCode::ACCEPTED,
            json!({"app_deployment": {"id": id, "deployments": rows}}),
        ));
    }
    let Some(app) = component else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such app"));
    };
    let id = deploy::enqueue(ctx, app.id, None).await?;
    Ok((
        StatusCode::ACCEPTED,
        json!({"deployment": {"id": id, "url": format!("/api/deployments/{id}")}}),
    ))
}

pub(crate) async fn deployment(ctx: &AppContext, id: i64) -> Result<Reply> {
    let Some(d) = deployments::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such deployment"));
    };
    let app = apps::Entity::find_by_id(d.app_id).one(&ctx.db).await?;
    let logs: Vec<String> = deployment_logs::since(&ctx.db, id, 0)
        .await?
        .into_iter()
        .map(|l| l.line)
        .collect();
    Ok((
        StatusCode::OK,
        json!({
            "deployment": {
                "id": d.id, "app": app.map(|a| a.slug), "status": d.status, "source": d.source,
                "commit": d.commit_sha, "image": d.image, "error": d.error,
                "created_at": d.created_at, "finished_at": d.finished_at,
            },
            "logs": logs,
        }),
    ))
}

pub(crate) async fn cancel_deployment(ctx: &AppContext, role: Role, id: i64) -> Result<Reply> {
    let Some(d) = deployments::Entity::find_by_id(id).one(&ctx.db).await? else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such deployment"));
    };
    let app = apps::Entity::find_by_id(d.app_id).one(&ctx.db).await?;
    if let Some(r) = app.as_ref().and_then(|a| locked(role, a)) {
        return Ok(r);
    }
    let hub = ctx
        .shared_store
        .get::<crate::loghub::LogHub>()
        .ok_or_else(|| Error::string("log hub missing"))?;
    if deploy::cancel(&ctx.db, &hub, id).await? {
        Ok((
            StatusCode::OK,
            json!({"deployment": {"id": id, "status": "cancelled"}}),
        ))
    } else {
        Ok(fail(
            StatusCode::CONFLICT,
            super::deployments::NOT_CANCELLABLE,
        ))
    }
}

/// Whose variables a call reaches: one component's, or its App's, which
/// every component of the App gets.
enum Owner {
    Component(i64),
    App(i64),
}

/// A component slug wins, like deploys; `app` (or an App slug) means the
/// App's variables.
async fn owner(ctx: &AppContext, slug: &str, app: bool) -> Result<Option<Owner>> {
    Ok(
        match crate::models::apps::Model::find_by_slug(&ctx.db, slug).await? {
            Some(c) if !app => Some(Owner::Component(c.id)),
            Some(c) => c.group_id.map(Owner::App),
            None => crate::models::groups::find_by_slug(&ctx.db, slug)
                .await?
                .map(|g| Owner::App(g.id)),
        },
    )
}

/// Whether an admin's Compose file reaches these variables, so only an
/// admin may change them, as in the panel.
/// Why only an admin may change `owner`'s variables, if only an admin may.
async fn admin_only(ctx: &AppContext, owner: &Owner) -> Result<Option<&'static str>> {
    let reached = match owner {
        Owner::Component(id) => crate::models::apps::Entity::find_by_id(*id)
            .one(&ctx.db)
            .await?
            .into_iter()
            .collect(),
        Owner::App(id) => crate::models::groups::components(&ctx.db, *id).await?,
    };
    Ok(if reached.iter().any(|c| c.public_port.is_some()) {
        Some(super::session::PUBLIC_PORT_OPEN)
    } else if reached.iter().any(crate::models::apps::Model::admin_only) {
        Some(ADMIN_COMPOSE)
    } else {
        None
    })
}

const ADMIN_COMPOSE: &str = "only an admin changes the variables of an admin's Compose file";

/// Variable names only: values stay sealed, as in the panel.
pub(crate) async fn variables(ctx: &AppContext, slug: &str, app: bool) -> Result<Reply> {
    let keys: Vec<String> = match owner(ctx, slug, app).await? {
        None => return Ok(fail(StatusCode::NOT_FOUND, "no such app")),
        Some(Owner::Component(id)) => env_vars::for_app(&ctx.db, id)
            .await?
            .into_iter()
            .map(|v| v.key)
            .collect(),
        Some(Owner::App(id)) => crate::models::groups::env(&ctx.db, id)
            .await?
            .into_iter()
            .map(|v| v.key)
            .collect(),
    };
    Ok((StatusCode::OK, json!({"variables": keys})))
}

/// Set one variable; it reaches the containers on the next deploy.
pub(crate) async fn set_variable(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    app: bool,
    key: &str,
    value: &str,
) -> Result<Reply> {
    let Some(owner) = owner(ctx, slug, app).await? else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such app"));
    };
    if let (true, Some(why)) = (role < Role::Admin, admin_only(ctx, &owner).await?) {
        return Ok(fail(StatusCode::FORBIDDEN, why));
    }
    let key = key.trim();
    if let Err(e) = env_vars::validate_key(key) {
        return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()));
    }
    let sealed = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?
        .seal(value);
    match owner {
        Owner::Component(id) => env_vars::upsert(&ctx.db, id, key, sealed).await?,
        Owner::App(id) => crate::models::groups::env_upsert(&ctx.db, id, key, sealed).await?,
    }
    variables(ctx, slug, app).await
}

pub(crate) async fn delete_variable(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    app: bool,
    key: &str,
) -> Result<Reply> {
    let Some(owner) = owner(ctx, slug, app).await? else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such app"));
    };
    if let (true, Some(why)) = (role < Role::Admin, admin_only(ctx, &owner).await?) {
        return Ok(fail(StatusCode::FORBIDDEN, why));
    }
    match owner {
        Owner::Component(id) => env_vars::remove(&ctx.db, id, key).await?,
        Owner::App(id) => crate::models::groups::env_remove(&ctx.db, id, key).await?,
    }
    variables(ctx, slug, app).await
}

/// Give component `slug` a domain, or none when `domain` is empty. Caddy
/// serves it at once, as when saved in the panel.
pub(crate) async fn set_domain(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    domain: &str,
) -> Result<Reply> {
    let Some(before) = crate::models::apps::Model::find_by_slug(&ctx.db, slug).await? else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such component"));
    };
    if let Some(r) = locked(role, &before) {
        return Ok(r);
    }
    let settings = ctx
        .shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))?;
    let reserved = crate::routing::Reserved::load(&ctx.db, &settings).await?;
    let domain = Some(domain.trim()).filter(|d| !d.is_empty());
    if domain.is_some() && before.role() != crate::models::apps::Role::Public {
        return Ok(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "only a public component takes a domain",
        ));
    }
    if let Some(d) = domain {
        let me = crate::routing::Asker {
            id: Some(before.id),
            group: before.group_id,
        };
        let refused = crate::models::apps::domain_refused(&ctx.db, d, &reserved, me).await?;
        if let Some(e) = refused {
            return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, e));
        }
    }
    let mut row: apps::ActiveModel = before.clone().into();
    // The redirect and the uploaded certificate follow, as from the form.
    let mut errors = crate::models::apps::FormErrors::new();
    crate::models::apps::follow_domain(&ctx.db, &reserved, &before, domain, &mut row, &mut errors)
        .await?;
    if let Some(e) = errors.remove("domain") {
        return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, e));
    }
    row.domain = Set(domain.map(str::to_string));
    let after = row.update(&ctx.db).await?;
    if after.domain != before.domain {
        super::apps::follow_address(ctx, &before, &after, &settings).await?;
        // The Caddy of the server the App runs on.
        crate::deploy::Deps::from_ctx(ctx)?
            .for_app(&after)
            .await?
            .sync_proxy(&ctx.db)
            .await?;
    }
    Ok((
        StatusCode::OK,
        json!({
            "component": {
                "slug": after.slug, "domain": after.domain,
                "url": crate::proxy::app_url(
                    &after,
                    &settings,
                    crate::deploy::Deps::server_of(&ctx.db, &after).await?.as_ref(),
                ),
            },
            // What the domain change did to the redirect and the uploaded
            // certificate, as the form says it.
            "notices": crate::models::apps::routing_notices(&before, &after),
        }),
    ))
}

/// What a viewer token hears when it asks for runtime logs.
const LOGS_NEED_DEVELOPER: &str =
    "runtime logs need a developer token: an App can print its secrets";

/// The last `lines` lines component `slug`'s containers printed.
pub(crate) async fn runtime_logs(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    lines: Option<usize>,
) -> Result<Reply> {
    if role < Role::Developer {
        return Ok(fail(StatusCode::FORBIDDEN, LOGS_NEED_DEVELOPER));
    }
    let Some(c) = crate::models::apps::Model::find_by_slug(&ctx.db, slug).await? else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such component"));
    };
    let deps = deploy::Deps::from_ctx(ctx)?.for_app(&c).await?;
    let targets = crate::runtime::targets(&deps, &c).await?;
    let n = lines
        .unwrap_or(crate::runtime::TAIL)
        .clamp(1, crate::runtime::MAX_TAIL);
    let tail = crate::runtime::tail(&deps, &targets, n).await?;
    let rows: Vec<Value> = tail
        .iter()
        .map(|l| {
            json!({
                "at": l.at, "text": l.text,
                "stream": if l.stderr { "stderr" } else { "stdout" },
            })
        })
        .collect();
    Ok((
        StatusCode::OK,
        json!({
            "component": c.slug,
            "running": crate::runtime::running(&deps, &targets).await?,
            "lines": rows,
        }),
    ))
}

/// Start, stop or restart component `slug` without a deploy. It runs in
/// the background: `202` once it started.
pub(crate) async fn control(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    action: crate::runtime::Action,
) -> Result<Reply> {
    let Some(c) = crate::models::apps::Model::find_by_slug(&ctx.db, slug).await? else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such component"));
    };
    if let Some(r) = locked(role, &c) {
        return Ok(r);
    }
    let deps = deploy::Deps::from_ctx(ctx)?.for_app(&c).await?;
    crate::runtime::act(&deps, &c, action).await?;
    Ok((
        StatusCode::ACCEPTED,
        json!({"component": {"slug": c.slug, "action": action.as_str()}}),
    ))
}

/// What a caller hears when it starts an import without `confirm`.
fn import_unconfirmed(slug: &str) -> Reply {
    fail(
        StatusCode::BAD_REQUEST,
        format!(
            "This loads the dump into {slug}, inside its container: a pg_dump custom-format \
             dump replaces the tables it holds, a SQL dump runs its statements, a mongodump \
             archive replaces the collections it holds. Send confirm: true to go ahead."
        ),
    )
}

/// The database component `slug` a caller with `role` may import into, or
/// the reply that says why not.
async fn import_target(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    confirm: bool,
) -> Result<std::result::Result<apps::Model, Reply>> {
    let Some(c) = crate::models::apps::Model::find_by_slug(&ctx.db, slug).await? else {
        return Ok(Err(fail(StatusCode::NOT_FOUND, "no such component")));
    };
    if let Some(r) = locked(role, &c) {
        return Ok(Err(r));
    }
    if !confirm {
        return Ok(Err(import_unconfirmed(slug)));
    }
    Ok(Ok(c))
}

fn import_started(id: i64) -> Reply {
    (
        StatusCode::ACCEPTED,
        json!({"import": {"id": id, "url": format!("/api/imports/{id}")}}),
    )
}

/// Load a dump from `url` or the backup storage's `key` into component
/// `slug`, in the background: `202` with the import's id.
pub(crate) async fn import_dump(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    url: &str,
    key: &str,
    confirm: bool,
) -> Result<Reply> {
    let app = match import_target(ctx, role, slug, confirm).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let source = crate::import::named_source(url, key).await?;
    let job = crate::import::Import::begin(ctx, &app, source).await?;
    let id = job.id();
    job.spawn(ctx, Ok(()));
    Ok(import_started(id))
}

/// What a viewer token hears when it asks for an import's log.
const IMPORT_NEEDS_DEVELOPER: &str =
    "an import's log needs a developer token: a database's errors can quote its data";

/// An import's status and the steps it logged.
pub(crate) async fn read_import(ctx: &AppContext, role: Role, id: i64) -> Result<Reply> {
    if role < Role::Developer {
        return Ok(fail(StatusCode::FORBIDDEN, IMPORT_NEEDS_DEVELOPER));
    }
    let Some(i) = crate::models::_entities::dump_imports::Entity::find_by_id(id)
        .one(&ctx.db)
        .await?
    else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such import"));
    };
    let app = apps::Entity::find_by_id(i.app_id).one(&ctx.db).await?;
    Ok((
        StatusCode::OK,
        json!({
            "import": {
                "id": i.id, "component": app.map(|a| a.slug), "source": i.source,
                "status": i.status, "error": i.error,
                "created_at": i.created_at, "finished_at": i.finished_at,
            },
            "log": i.log.lines().collect::<Vec<_>>(),
        }),
    ))
}

/// A JSON body whose rejection answers `{"error": ...}` like every other
/// API error, not axum's plain text.
struct Body<T>(T);

impl<T, S> axum::extract::FromRequest<S> for Body<T>
where
    Json<T>: axum::extract::FromRequest<S, Rejection = axum::extract::rejection::JsonRejection>,
    S: Send + Sync,
{
    type Rejection = Response;

    async fn from_request(
        req: axum::extract::Request,
        state: &S,
    ) -> std::result::Result<Self, Response> {
        match Json::<T>::from_request(req, state).await {
            Ok(Json(v)) => Ok(Self(v)),
            Err(r) => Err(send(fail(r.status(), r.body_text()))),
        }
    }
}

async fn list_apps(State(ctx): State<AppContext>, headers: HeaderMap) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, false).await {
        return Ok(r);
    }
    Ok(send(answer(apps_list(&ctx).await)))
}

#[derive(serde::Deserialize, Default)]
struct DeployQuery {
    #[serde(default)]
    all: bool,
}

async fn deploy_app(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<DeployQuery>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(deploy(&ctx, role, &slug, q.all).await)))
}

async fn cancel_deployment_call(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(cancel_deployment(&ctx, role, id).await)))
}

async fn read_deployment(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, false).await {
        return Ok(r);
    }
    Ok(send(answer(deployment(&ctx, id).await)))
}

#[derive(serde::Deserialize)]
struct ComponentsQuery {
    app: Option<String>,
}

async fn list_components(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Query(q): Query<ComponentsQuery>,
) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, false).await {
        return Ok(r);
    }
    Ok(send(answer(components(&ctx, q.app.as_deref()).await)))
}

#[derive(serde::Deserialize, Default)]
struct ScopeQuery {
    #[serde(default)]
    app: bool,
}

async fn list_variables(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<ScopeQuery>,
) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, false).await {
        return Ok(r);
    }
    Ok(send(answer(variables(&ctx, &slug, q.app).await)))
}

#[derive(serde::Deserialize)]
struct NewVariable {
    key: String,
    #[serde(default)]
    value: String,
}

async fn put_variable(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<ScopeQuery>,
    Body(v): Body<NewVariable>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(
        set_variable(&ctx, role, &slug, q.app, &v.key, &v.value).await,
    )))
}

async fn remove_variable(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path((slug, key)): Path<(String, String)>,
    Query(q): Query<ScopeQuery>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(
        delete_variable(&ctx, role, &slug, q.app, &key).await,
    )))
}

/// `domain` is required: a typo in the field name must not take a site
/// offline. `""` removes the domain.
#[derive(serde::Deserialize)]
struct NewDomain {
    domain: String,
}

async fn put_domain(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Body(d): Body<NewDomain>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(set_domain(&ctx, role, &slug, &d.domain).await)))
}

#[derive(serde::Deserialize)]
struct LogsQuery {
    lines: Option<usize>,
}

async fn read_logs(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<LogsQuery>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, false).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(runtime_logs(&ctx, role, &slug, q.lines).await)))
}

async fn act(
    ctx: &AppContext,
    headers: &HeaderMap,
    slug: &str,
    action: crate::runtime::Action,
) -> Result<Response> {
    let role = match authorized(ctx, headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(control(ctx, role, slug, action).await)))
}

async fn start(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    act(&ctx, &headers, &slug, crate::runtime::Action::Start).await
}

async fn stop(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    act(&ctx, &headers, &slug, crate::runtime::Action::Stop).await
}

async fn restart(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    act(&ctx, &headers, &slug, crate::runtime::Action::Restart).await
}

#[derive(serde::Deserialize)]
struct NewImport {
    #[serde(default)]
    url: String,
    #[serde(default)]
    key: String,
    #[serde(default)]
    confirm: bool,
}

async fn start_import(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Body(i): Body<NewImport>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(
        import_dump(&ctx, role, &slug, &i.url, &i.key, i.confirm).await,
    )))
}

#[derive(serde::Deserialize, Default)]
struct ConfirmQuery {
    #[serde(default)]
    confirm: bool,
}

/// The request body is the dump: it streams to disk, never past the limit.
async fn upload_import(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<ConfirmQuery>,
    body: axum::body::Body,
) -> Result<Response> {
    use futures_util::StreamExt;
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    let reply = async {
        let app = match import_target(&ctx, role, &slug, q.confirm).await? {
            Ok(a) => a,
            Err(r) => return Ok(r),
        };
        let mut job = crate::import::Import::begin(
            &ctx,
            &app,
            crate::import::Source::Upload("via the API".into()),
        )
        .await?;
        let mut stream = body.into_data_stream();
        let received = async {
            while let Some(chunk) = stream.next().await {
                let chunk =
                    chunk.map_err(|e| Error::BadRequest(format!("The upload stopped: {e}")))?;
                job.receive(&chunk).await?;
            }
            Ok::<(), Error>(())
        }
        .await;
        let id = job.id();
        let failed = received.as_ref().err().map(crate::import::message);
        job.spawn(&ctx, received);
        Ok(match failed {
            None => import_started(id),
            Some(why) => fail(StatusCode::BAD_REQUEST, why),
        })
    }
    .await;
    Ok(send(answer(reply)))
}

async fn get_import(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, false).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(read_import(&ctx, role, id).await)))
}

/// The new-token form, opened in the drawer from the API page. Once made,
/// it shows the token once, with no-store so no cache keeps it.
fn token_form(v: &Views, fresh: Option<(&str, &str)>) -> Result<Response> {
    let mut res = super::settings::form_page(
        v,
        "settings/token_new.html",
        "api",
        json!({"fresh_name": fresh.map(|f| f.0), "fresh_token": fresh.map(|f| f.1)}),
        None,
        StatusCode::OK,
    )?;
    if fresh.is_some() {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(res)
}

async fn new_token(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    token_form(&v, None)
}

async fn tokens_page(ctx: &AppContext, v: &Views) -> Result<Response> {
    let tokens = api_tokens::list(&ctx.db).await?;
    // Whose each token is, so a member's can be revoked on their own.
    let owners: std::collections::HashMap<i64, String> = users::Entity::find()
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|u| (u.id, u.email))
        .collect();
    let rows: Vec<_> = tokens
        .iter()
        .map(|t| {
            json!({
                "id": t.id, "name": t.name, "role": t.role,
                "owner": t.user_id.and_then(|id| owners.get(&id)),
                "created": t.created_at.format("%Y-%m-%d").to_string(),
                "used": t.last_used_at.map(|u| u.format("%Y-%m-%d %H:%M").to_string()),
            })
        })
        .collect();
    format::render().view(
        v,
        "settings/api.html",
        data!({"section": "api", "tokens": rows}),
    )
}

async fn show(State(ctx): State<AppContext>, ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    tokens_page(&ctx, &v).await
}

#[derive(serde::Deserialize)]
struct NewToken {
    #[serde(default)]
    name: String,
    #[serde(default)]
    role: String,
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    super::session::Member(me): super::session::Member,
    Form(f): Form<NewToken>,
) -> Result<Response> {
    let name = match f.name.trim() {
        "" => "token",
        n => n,
    };
    // No role means admin, the default; any other unknown value is refused
    // rather than widened.
    let role = match f.role.as_str() {
        "" => "admin",
        r => match Role::parse(r) {
            Some(known) => known.as_str(),
            None => {
                return Ok((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Pick admin, developer or viewer.",
                )
                    .into_response())
            }
        },
    };
    let (_, token) = api_tokens::issue(&ctx.db, name, role, me.id).await?;
    token_form(&v, Some((name, &token)))
}

async fn revoke(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    api_tokens::Entity::delete_by_id(id).exec(&ctx.db).await?;
    format::redirect("/settings/api")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/api/apps", get(list_apps))
        .add("/api/apps/{slug}/deploy", post(deploy_app))
        .add("/api/deployments/{id}", get(read_deployment))
        .add("/api/deployments/{id}/cancel", post(cancel_deployment_call))
        .add("/api/components", get(list_components))
        .add(
            "/api/apps/{slug}/variables",
            get(list_variables).put(put_variable),
        )
        .add("/api/apps/{slug}/variables/{key}", delete(remove_variable))
        .add("/api/apps/{slug}/domain", put(put_domain))
        .add("/api/apps/{slug}/logs", get(read_logs))
        .add("/api/apps/{slug}/start", post(start))
        .add("/api/apps/{slug}/stop", post(stop))
        .add("/api/apps/{slug}/restart", post(restart))
        .add("/api/apps/{slug}/import", post(start_import))
        .add(
            "/api/apps/{slug}/import/upload",
            post(upload_import).layer(axum::extract::DefaultBodyLimit::disable()),
        )
        .add("/api/imports/{id}", get(get_import))
        .add("/api/mcp", post(super::mcp::rpc))
        .add("/settings/api", get(show))
        .add("/settings/api/tokens", post(create))
        .add("/settings/api/tokens/new", get(new_token))
        .add("/settings/api/tokens/{id}/delete", post(revoke))
}
