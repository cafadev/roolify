//! The JSON API, for CI, scripts, agents and the MCP endpoint: create
//! components and databases, list them and the servers, deploy, roll back
//! or cancel, read a deploy and what a component prints, start, stop or
//! restart it, set variables and domains, back up and restore, import a
//! database dump, delete.
//! Every call but the OpenAPI spec needs `Authorization: Bearer <token>`;
//! tokens are made and revoked on Settings > API. A token acts with its own
//! role capped by its owner's: a viewer token, or any token of a Viewer,
//! only reads. Every handler checks the token with [`authorized`].

mod compose;
mod resources;

pub(crate) use compose::apply;

pub(crate) use resources::{
    new_environment, new_project, new_volume, patch_component, read_component,
};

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

/// What a token hears while the panel requires 2FA its owner has not set up.
const NEEDS_2FA: &str =
    "this panel requires 2FA: the token's owner must turn it on in Settings > Security";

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
        // A save hook refused a project outside the caller's scope.
        e if e.to_string().contains(crate::scope::OUTSIDE) => {
            fail(StatusCode::NOT_FOUND, "not found")
        }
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
    // While the panel requires 2FA, a token waits for its owner's.
    let missing = match ctx.shared_store.get::<SecretKey>() {
        Some(key) => crate::models::two_factors::missing(&ctx.db, &key, owner.id).await,
        None => Ok(true),
    };
    if missing.unwrap_or(true) {
        return Err(send(fail(StatusCode::FORBIDDEN, NEEDS_2FA)));
    }
    let role = t.effective_role(owner.role());
    if write && role < Role::Developer {
        return Err(send(fail(StatusCode::FORBIDDEN, READ_ONLY)));
    }
    // The token reaches its owner's projects, narrowed to its own list; a
    // path outside them answers as if it did not exist.
    let access = crate::scope::Access::of_member(owner.role(), owner.projects.as_deref())
        .and(crate::scope::Access::parse(t.projects.as_deref()));
    if !crate::scope::enter(&ctx.db, access).await.unwrap_or(false) {
        return Err(send(fail(StatusCode::NOT_FOUND, "not found")));
    }
    super::audit::actor(format!("token {} ({})", t.name, owner.email));
    Ok(role)
}

pub(crate) async fn apps_list(ctx: &AppContext) -> Result<Reply> {
    let rows: Vec<_> = apps::Entity::find()
        .filter(crate::scope::filter(apps::Column::ProjectId))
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
    let groups = app_groups::Entity::find()
        .filter(crate::scope::filter(app_groups::Column::ProjectId))
        .all(&ctx.db)
        .await?;
    let mut q = apps::Entity::find()
        .filter(crate::scope::filter(apps::Column::ProjectId))
        .order_by_asc(apps::Column::Slug);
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

/// Whose variables a call reaches: one component's, its App's, which every
/// component of the App gets, or its environment's, which every App gets.
enum Owner {
    Component(i64),
    App(i64),
    Environment(i64),
}

/// The components `owner`'s variables reach.
async fn reached(ctx: &AppContext, owner: &Owner) -> Result<Vec<crate::models::apps::Model>> {
    let q = apps::Entity::find();
    Ok(match owner {
        Owner::Component(id) => q.filter(apps::Column::Id.eq(*id)).all(&ctx.db).await?,
        Owner::App(id) => crate::models::groups::components(&ctx.db, *id).await?,
        Owner::Environment(id) => {
            let members = app_groups::Entity::find()
                .filter(app_groups::Column::EnvironmentId.eq(*id))
                .all(&ctx.db)
                .await?;
            q.filter(apps::Column::GroupId.is_in(members.iter().map(|g| g.id)))
                .all(&ctx.db)
                .await?
        }
    })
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

/// Why only an admin may change `owner`'s variables, if only an admin may:
/// an admin's Compose file reads them, or a database behind an open port.
async fn admin_only(ctx: &AppContext, owner: &Owner) -> Result<Option<&'static str>> {
    let reached = reached(ctx, owner).await?;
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
    match owner(ctx, slug, app).await? {
        None => Ok(fail(StatusCode::NOT_FOUND, "no such app")),
        Some(owner) => variables_of(ctx, &owner).await,
    }
}

async fn variables_of(ctx: &AppContext, owner: &Owner) -> Result<Reply> {
    let db = &ctx.db;
    let keys: Vec<String> = match owner {
        Owner::Component(id) => {
            let rows = env_vars::for_app(db, *id).await?;
            rows.into_iter().map(|v| v.key).collect()
        }
        Owner::App(id) => {
            let rows = crate::models::groups::env(db, *id).await?;
            rows.into_iter().map(|v| v.key).collect()
        }
        Owner::Environment(id) => {
            let rows = crate::models::environments::env(db, *id).await?;
            rows.into_iter().map(|v| v.key).collect()
        }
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
    match owner(ctx, slug, app).await? {
        None => Ok(fail(StatusCode::NOT_FOUND, "no such app")),
        Some(owner) => set_variable_of(ctx, role, &owner, key, value).await,
    }
}

async fn set_variable_of(
    ctx: &AppContext,
    role: Role,
    owner: &Owner,
    key: &str,
    value: &str,
) -> Result<Reply> {
    if let (true, Some(why)) = (role < Role::Admin, admin_only(ctx, owner).await?) {
        return Ok(fail(StatusCode::FORBIDDEN, why));
    }
    let key = key.trim();
    if let Err(e) = env_vars::validate_key(key) {
        return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, e.to_string()));
    }
    write_variable(ctx, owner, key, value).await?;
    variables_of(ctx, owner).await
}

/// Seal `value` and store it as `owner`'s variable `key`.
async fn write_variable(ctx: &AppContext, owner: &Owner, key: &str, value: &str) -> Result<()> {
    let sealed = ctx
        .shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?
        .seal(value);
    match owner {
        Owner::Component(id) => env_vars::upsert(&ctx.db, *id, key, sealed).await?,
        Owner::App(id) => crate::models::groups::env_upsert(&ctx.db, *id, key, sealed).await?,
        Owner::Environment(id) => {
            crate::models::environments::env_upsert(&ctx.db, *id, key, sealed).await?;
        }
    }
    Ok(())
}

/// Which database to link, and under which variable.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Link {
    pub(crate) database: String,
    #[serde(default)]
    pub(crate) variable: String,
    #[serde(default)]
    pub(crate) overwrite: bool,
}

/// The project of component or App `slug`, and the servers (`None`: the
/// panel host) the variables of `owner` are read on.
async fn placement(ctx: &AppContext, slug: &str, owner: &Owner) -> Result<(i64, Vec<Option<i64>>)> {
    let project = crate::scope::project_of(&ctx.db, crate::scope::Kind::App, slug)
        .await?
        .ok_or(Error::NotFound)?;
    let readers = reached(ctx, owner).await?;
    Ok((project, readers.iter().map(|c| c.server_id).collect()))
}

/// Write database `l.database`'s connection URL, password included, as
/// variable `l.variable` (`DATABASE_URL` by default) of `slug`, as
/// [`set_variable`] does. The URL is built and sealed here and never
/// returned. Only a database of the same project; see
/// [`super::apps::connection_for`] for one on another server.
pub(crate) async fn link(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    app: bool,
    l: Link,
) -> Result<Reply> {
    let unprocessable = |m: String| Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, m));
    let Some(owner) = owner(ctx, slug, app).await? else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such app"));
    };
    if let (true, Some(why)) = (role < Role::Admin, admin_only(ctx, &owner).await?) {
        return Ok(fail(StatusCode::FORBIDDEN, why));
    }
    let Some(db) = crate::models::apps::Model::find_by_slug(&ctx.db, l.database.trim()).await?
    else {
        return Ok(fail(StatusCode::NOT_FOUND, "no such database"));
    };
    if crate::models::databases::find(&db.kind).is_none() {
        return unprocessable(format!("{} is not a database", db.slug));
    }
    // An open port makes the password an Admin's, as in the panel's reveal.
    if let Some(r) = locked(role, &db) {
        return Ok(r);
    }
    let (project, readers) = placement(ctx, slug, &owner).await?;
    if db.project_id != project {
        return unprocessable(format!("{} is in another project", db.slug));
    }
    let url = match super::apps::connection_for(ctx, &db, &readers).await? {
        Ok(url) => url,
        Err(why) => return unprocessable(why),
    };
    let key = match l.variable.trim() {
        "" => "DATABASE_URL",
        k => k,
    };
    if let Err(e) = env_vars::validate_key(key) {
        return unprocessable(e.to_string());
    }
    let (_, names) = variables(ctx, slug, app).await?;
    let taken = names["variables"]
        .as_array()
        .is_some_and(|v| v.iter().any(|n| n == key));
    if taken && !l.overwrite {
        return Ok(fail(
            StatusCode::CONFLICT,
            format!("{key} is already set; send overwrite: true to replace it"),
        ));
    }
    write_variable(ctx, &owner, key, &url).await?;
    Ok((
        StatusCode::OK,
        json!({
            "linked": {"database": db.slug, "variable": key, "to": slug, "shared": app},
            "applies": "on the next deploy",
        }),
    ))
}

/// The projects, by name.
pub(crate) async fn projects_list(ctx: &AppContext) -> Result<Reply> {
    let rows: Vec<Value> = crate::models::_entities::projects::Entity::find()
        .filter(crate::scope::filter(
            crate::models::_entities::projects::Column::Id,
        ))
        .order_by_asc(crate::models::_entities::projects::Column::Name)
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|p| json!({"slug": p.slug, "name": p.name, "description": p.description}))
        .collect();
    Ok((StatusCode::OK, json!({"projects": rows})))
}

/// The most deploys one page holds.
const MAX_PER_PAGE: u64 = 100;

/// Component `slug`'s deploys, newest first, `per_page` (20 by default,
/// at most 100) at a time from page 1.
pub(crate) async fn deployments_list(
    ctx: &AppContext,
    slug: &str,
    page: Option<u64>,
    per_page: Option<u64>,
) -> Result<Reply> {
    use sea_orm::QuerySelect;
    let Some(page) = page.unwrap_or(1).checked_sub(1) else {
        return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, "pages start at 1"));
    };
    let per_page = per_page.unwrap_or(20).clamp(1, MAX_PER_PAGE);
    // SQLite takes an offset up to i64::MAX; a page past that is refused.
    let Some(offset) = page
        .checked_mul(per_page)
        .filter(|o| i64::try_from(*o).is_ok())
    else {
        return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, "page is too large"));
    };
    let c = match component_or_404(ctx, slug).await? {
        Ok(c) => c,
        Err(r) => return Ok(r),
    };
    let mut rows = deployments::Entity::find()
        .filter(deployments::Column::AppId.eq(c.id))
        .order_by_desc(deployments::Column::Id)
        .offset(offset)
        .limit(per_page + 1)
        .all(&ctx.db)
        .await?;
    let has_more = u64::try_from(rows.len()).unwrap_or(u64::MAX) > per_page;
    rows.truncate(usize::try_from(per_page).unwrap_or(usize::MAX));
    let list: Vec<Value> = rows
        .into_iter()
        .map(|d| {
            json!({
                "id": d.id, "status": d.status, "source": d.source, "image": d.image,
                "commit": d.commit_sha, "error": d.error, "live": c.current_deployment_id == Some(d.id),
                "created_at": d.created_at, "finished_at": d.finished_at,
            })
        })
        .collect();
    Ok((
        StatusCode::OK,
        json!({
            "component": c.slug, "page": page + 1, "per_page": per_page,
            "has_more": has_more, "deployments": list,
        }),
    ))
}

pub(crate) async fn delete_variable(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    app: bool,
    key: &str,
) -> Result<Reply> {
    match owner(ctx, slug, app).await? {
        None => Ok(fail(StatusCode::NOT_FOUND, "no such app")),
        Some(owner) => remove_variable_of(ctx, role, &owner, key).await,
    }
}

async fn remove_variable_of(
    ctx: &AppContext,
    role: Role,
    owner: &Owner,
    key: &str,
) -> Result<Reply> {
    if let (true, Some(why)) = (role < Role::Admin, admin_only(ctx, owner).await?) {
        return Ok(fail(StatusCode::FORBIDDEN, why));
    }
    match owner {
        Owner::Component(id) => env_vars::remove(&ctx.db, *id, key).await?,
        Owner::App(id) => crate::models::groups::env_remove(&ctx.db, *id, key).await?,
        Owner::Environment(id) => {
            crate::models::environments::env_remove(&ctx.db, *id, key).await?;
        }
    }
    variables_of(ctx, owner).await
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

/// A `422` naming each refused field, as the panel's form shows them:
/// `error` joins them in one line, `errors` keeps them by field.
fn refused(errors: &crate::models::apps::FormErrors) -> Reply {
    let line: Vec<String> = errors.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({"error": line.join("; "), "errors": errors}),
    )
}

fn settings(ctx: &AppContext) -> Result<Settings> {
    ctx.shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))
}

/// What a create call answers about component `c`. The deploy key is the
/// public half; nothing secret is in it.
async fn described(ctx: &AppContext, c: &crate::models::apps::Model) -> Result<Value> {
    let server = deploy::Deps::server_of(&ctx.db, c).await?;
    let app = match c.group_id {
        Some(g) => app_groups::Entity::find_by_id(g)
            .one(&ctx.db)
            .await?
            .map(|g| g.slug),
        None => None,
    };
    Ok(json!({
        "slug": c.slug, "name": c.name, "app": app, "kind": c.kind, "role": c.role().as_str(),
        "image": c.image, "git_url": c.git_url, "git_branch": c.git_branch, "port": c.port,
        "domain": c.domain, "domains": routes_of(c),
        "health_path": c.health_path, "command": c.command,
        "server_id": c.server_id.unwrap_or_default(),
        "current_deployment_id": c.current_deployment_id,
        "url": crate::proxy::app_url(c, &settings(ctx)?, server.as_ref()),
        "server": server.map(|s| s.name), "deploy_key": c.deploy_key_pub,
    }))
}

/// More domains, one per entry.
fn routes_of(c: &crate::models::apps::Model) -> Vec<&str> {
    c.domains
        .as_deref()
        .map_or_else(Vec::new, |d| d.lines().collect())
}

async fn component_or_404(
    ctx: &AppContext,
    slug: &str,
) -> Result<std::result::Result<crate::models::apps::Model, Reply>> {
    Ok(crate::models::apps::Model::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "no such component")))
}

/// A new App, with no components yet. Unknown fields are refused, so a
/// typo never drops a setting silently.
#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewApp {
    name: String,
    #[serde(default)]
    project: String,
    #[serde(default)]
    environment: String,
}

/// Create the App its components are then added to.
pub(crate) async fn new_app(ctx: &AppContext, a: NewApp) -> Result<Reply> {
    use crate::models::projects;
    let project = match a.project.trim() {
        "" => {
            projects::Entity::find_by_id(projects::DEFAULT_ID)
                .one(&ctx.db)
                .await?
        }
        p => projects::Model::find_by_slug(&ctx.db, p).await?,
    };
    let Some(project) = project else {
        return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, "no such project"));
    };
    let form = super::groups::NewApp {
        name: a.name,
        project_id: project.id.to_string(),
        environment: a.environment,
    };
    Ok(match super::groups::create_app(ctx, &form).await? {
        Ok(app) => (
            StatusCode::CREATED,
            json!({"app": {"slug": app.slug, "name": app.name, "project": project.slug}}),
        ),
        Err(errors) => refused(&errors),
    })
}

/// The App `slug` a component is to join, or how to get one.
async fn app_to_join(
    ctx: &AppContext,
    slug: &str,
) -> Result<std::result::Result<crate::models::groups::Model, Reply>> {
    if slug.trim().is_empty() {
        return Ok(Err(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "app is required: create the App first with POST /api/apps (the MCP tool create_app), then give its slug as app",
        )));
    }
    Ok(crate::models::groups::find_by_slug(&ctx.db, slug.trim())
        .await?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "no such app")))
}

/// Component `name` of App `app`. Unknown fields are refused, so a typo
/// never drops a setting silently.
#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewComponent {
    #[serde(default)]
    app: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    image: String,
    #[serde(default)]
    git_url: String,
    #[serde(default)]
    git_branch: String,
    port: Option<u16>,
    #[serde(default)]
    domain: String,
    #[serde(default)]
    domains: Vec<String>,
    #[serde(default)]
    health_path: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    command: String,
    /// See [`crate::models::servers::pick`].
    server: Option<i64>,
}

/// Create a component as the panel's Add service form does, Compose aside:
/// an admin's Compose file skips the screening, so it stays in the panel.
pub(crate) async fn new_component(ctx: &AppContext, role: Role, a: NewComponent) -> Result<Reply> {
    let app = match app_to_join(ctx, &a.app).await? {
        Ok(app) => app,
        Err(r) => return Ok(r),
    };
    let source = match (a.image.trim().is_empty(), a.git_url.trim().is_empty()) {
        (false, true) => "image",
        (true, false) => "git",
        _ => {
            return Ok(fail(
                StatusCode::UNPROCESSABLE_ENTITY,
                "give either image or git_url",
            ))
        }
    };
    let form = crate::models::apps::AppForm {
        source: source.into(),
        image: a.image,
        git_url: a.git_url,
        git_branch: a.git_branch,
        port: a.port.map(|p| p.to_string()).unwrap_or_default(),
        domain: a.domain,
        domains: a.domains.join("\n"),
        health_path: a.health_path,
        group: app.slug,
        name: a.name,
        role: a.role,
        command: a.command,
        server: a.server.map(|s| s.to_string()),
        ..Default::default()
    };
    match super::apps::create_component(ctx, &form, role < Role::Admin).await? {
        Ok(c) => Ok((
            StatusCode::CREATED,
            json!({"component": described(ctx, &c).await?}),
        )),
        Err(errors) => Ok(refused(&errors)),
    }
}

/// A new database component, `name` of App `app`.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewDatabase {
    #[serde(default)]
    app: String,
    name: String,
    kind: String,
    #[serde(default)]
    image: String,
    /// See [`crate::models::servers::pick`].
    server: Option<i64>,
}

/// Create a database and queue its first deploy. Its password stays
/// sealed: the answer names the variable that holds it, never its value.
pub(crate) async fn new_database(ctx: &AppContext, d: NewDatabase) -> Result<Reply> {
    let app = match app_to_join(ctx, &d.app).await? {
        Ok(app) => app,
        Err(r) => return Ok(r),
    };
    let form = super::databases::DatabaseForm {
        slug: d.name,
        kind: d.kind,
        project_id: app.project_id.to_string(),
        group: app.slug,
        server: d.server.map(|s| s.to_string()),
        image: d.image,
    };
    let (c, id) = match super::databases::create_database(ctx, &form).await? {
        Ok(made) => made,
        Err(errors) => return Ok(refused(&errors)),
    };
    let kind = crate::models::databases::find(&c.kind).ok_or_else(|| Error::string("kind"))?;
    Ok((
        StatusCode::CREATED,
        json!({
            "component": described(ctx, &c).await?,
            "deployment": {"id": id, "url": format!("/api/deployments/{id}")},
            "connection_url": kind.url(&c.slug, "<password>"),
            "password_variable": kind.password_var,
        }),
    ))
}

/// Delete component `slug`, as its Settings page does. Its App goes with its
/// last component, unless `keep_app`.
pub(crate) async fn delete_component(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    keep_app: bool,
) -> Result<Reply> {
    let c = match component_or_404(ctx, slug).await? {
        Ok(c) => c,
        Err(r) => return Ok(r),
    };
    if let Some(r) = locked(role, &c) {
        return Ok(r);
    }
    Ok(
        match super::deployments::delete_component(ctx, &c, keep_app).await? {
            Ok(()) => (StatusCode::OK, json!({"deleted": {"slug": c.slug}})),
            Err(why) => fail(StatusCode::UNPROCESSABLE_ENTITY, why),
        },
    )
}

/// Serve deploy `to` of component `slug` again, or without one, the last
/// successful deploy before the live one.
pub(crate) async fn rollback(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    to: Option<i64>,
) -> Result<Reply> {
    let c = match component_or_404(ctx, slug).await? {
        Ok(c) => c,
        Err(r) => return Ok(r),
    };
    if let Some(r) = locked(role, &c) {
        return Ok(r);
    }
    let d = match (to, c.current_deployment_id) {
        (Some(id), _) => match deployments::Entity::find_by_id(id).one(&ctx.db).await? {
            Some(d) if d.app_id == c.id => d,
            _ => return Ok(fail(StatusCode::NOT_FOUND, "no such deployment")),
        },
        (None, Some(live)) => match deployments::Entity::find()
            .filter(deployments::Column::AppId.eq(c.id))
            .filter(deployments::Column::Status.eq("succeeded"))
            .filter(deployments::Column::Id.lt(live))
            .order_by_desc(deployments::Column::Id)
            .one(&ctx.db)
            .await?
        {
            Some(d) => d,
            None => return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, NO_EARLIER)),
        },
        (None, None) => return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, NO_EARLIER)),
    };
    let from = d.id;
    Ok(match super::deployments::roll_back(ctx, &c, d).await? {
        Ok(id) => (
            StatusCode::ACCEPTED,
            json!({"deployment": {"id": id, "url": format!("/api/deployments/{id}"), "from": from}}),
        ),
        Err(why) => fail(StatusCode::UNPROCESSABLE_ENTITY, why),
    })
}

const NO_EARLIER: &str = "there is no earlier successful deploy to go back to";

/// Replace component `slug`'s More domains, checked and served as when
/// saved in its Settings. An empty list removes them.
pub(crate) async fn set_domains(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    domains: &[String],
) -> Result<Reply> {
    let before = match component_or_404(ctx, slug).await? {
        Ok(c) => c,
        Err(r) => return Ok(r),
    };
    if let Some(r) = locked(role, &before) {
        return Ok(r);
    }
    let form = crate::models::apps::AppForm {
        domains: domains.join("\n"),
        ..before.form()
    };
    match super::apps::save_component(ctx, &before, &form, role < Role::Admin).await? {
        Ok(after) => Ok((
            StatusCode::OK,
            json!({"component": {"slug": after.slug, "domains": routes_of(&after)}}),
        )),
        Err(errors) => Ok(refused(&errors)),
    }
}

/// Component `slug`'s backup schedule and its last ten backups.
pub(crate) async fn backups(ctx: &AppContext, slug: &str) -> Result<Reply> {
    let c = match component_or_404(ctx, slug).await? {
        Ok(c) => c,
        Err(r) => return Ok(r),
    };
    let s = super::backups::section(ctx, Some(c.id)).await?;
    Ok((
        StatusCode::OK,
        json!({
            "component": c.slug,
            "schedule": {"enabled": s["job"]["enabled"], "time": s["time"], "keep": s["job"]["keep"]},
            "has_target": s["has_target"],
            "backups": s["list"],
        }),
    ))
}

/// Start a backup of component `slug` now; it runs in the background.
pub(crate) async fn backup_now(ctx: &AppContext, role: Role, slug: &str) -> Result<Reply> {
    let c = match component_or_404(ctx, slug).await? {
        Ok(c) => c,
        Err(r) => return Ok(r),
    };
    if let Some(r) = locked(role, &c) {
        return Ok(r);
    }
    if super::backups::section(ctx, Some(c.id)).await?["has_target"] != true {
        return Ok(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "set up a bucket on the Settings page first",
        ));
    }
    let job = super::backups::job_for(&ctx.db, Some(c.id)).await?;
    let ctx2 = ctx.clone();
    tokio::spawn(async move {
        if let Err(e) = crate::backup::run(&ctx2, &job).await {
            tracing::warn!(job = job.id, error = %e, "backup did not run");
        }
    });
    Ok((
        StatusCode::ACCEPTED,
        json!({"backup": {"component": c.slug, "status": "started", "url": format!("/api/apps/{}/backups", c.slug)}}),
    ))
}

/// Put backup `id` back into its component, as its Settings page does:
/// it answers once the restore ended.
pub(crate) async fn restore(ctx: &AppContext, role: Role, id: i64) -> Result<Reply> {
    use crate::models::_entities::{backup_jobs, backups};
    let no_backup = || Ok(fail(StatusCode::NOT_FOUND, "no such backup"));
    let Some(b) = backups::Entity::find_by_id(id).one(&ctx.db).await? else {
        return no_backup();
    };
    let Some(job) = backup_jobs::Entity::find_by_id(b.job_id)
        .one(&ctx.db)
        .await?
    else {
        return no_backup();
    };
    let Some(app_id) = job.app_id else {
        return Ok(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "the panel's own backups restore with the restore_panel task on the server",
        ));
    };
    let Some(c) = apps::Entity::find_by_id(app_id).one(&ctx.db).await? else {
        return no_backup();
    };
    if let Some(r) = locked(role, &c) {
        return Ok(r);
    }
    let Some(claim) = crate::backup::Restoring::begin(c.id) else {
        return Ok(fail(
            StatusCode::CONFLICT,
            format!("a restore is already running for {}", c.slug),
        ));
    };
    crate::backup::restore_detached(ctx, id, claim).await?;
    Ok((
        StatusCode::OK,
        json!({"backup": {"id": id, "component": c.slug, "status": "restored"}}),
    ))
}

/// The servers Apps can run on; an App on none runs on the panel's host.
/// Their SSH keys and users stay in the panel.
/// The database component `slug` a caller with `role` may import into, or
/// the reply that says why not.
async fn import_target(
    ctx: &AppContext,
    role: Role,
    slug: &str,
) -> Result<std::result::Result<apps::Model, Reply>> {
    let Some(c) = crate::models::apps::Model::find_by_slug(&ctx.db, slug).await? else {
        return Ok(Err(fail(StatusCode::NOT_FOUND, "no such component")));
    };
    if let Some(r) = locked(role, &c) {
        return Ok(Err(r));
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
) -> Result<Reply> {
    let app = match import_target(ctx, role, slug).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let source = crate::dump_import::named_source(url, key).await?;
    let job = crate::dump_import::Import::begin(ctx, &app, source).await?;
    let id = job.id();
    job.spawn(ctx, Ok(()));
    Ok(import_started(id))
}

/// Copy the database in container `source` into component `target` on the
/// same server, in the background: `202` with the import's id.
pub(crate) async fn import_copy(
    ctx: &AppContext,
    role: Role,
    source: &str,
    target: &str,
    replace: bool,
) -> Result<Reply> {
    if let Some(r) = import_refusal(role) {
        return Ok(r);
    }
    let app = match import_target(ctx, role, target).await? {
        Ok(a) => a,
        Err(r) => return Ok(r),
    };
    let job = crate::import::copy::begin(ctx, source, &app, replace).await?;
    super::audit::target(format!("{source} -> {}", app.slug));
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

pub(crate) async fn servers_list(ctx: &AppContext) -> Result<Reply> {
    let rows: Vec<Value> = crate::models::servers::all(&ctx.db)
        .await?
        .into_iter()
        .map(|s| {
            json!({
                "id": s.id, "name": s.name, "host": s.host, "status": s.status,
                "swarm": s.swarm, "base_domain": s.base_domain,
            })
        })
        .collect();
    Ok((StatusCode::OK, json!({"servers": rows})))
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

async fn create_app(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Body(a): Body<NewApp>,
) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, true).await {
        return Ok(r);
    }
    Ok(send(answer(new_app(&ctx, a).await)))
}

async fn create_component(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Body(c): Body<NewComponent>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(new_component(&ctx, role, c).await)))
}

async fn create_database(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Body(d): Body<NewDatabase>,
) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, true).await {
        return Ok(r);
    }
    Ok(send(answer(new_database(&ctx, d).await)))
}

#[derive(serde::Deserialize, Default)]
struct DeleteQuery {
    #[serde(default)]
    keep_app: bool,
}

async fn delete_app(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<DeleteQuery>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(
        delete_component(&ctx, role, &slug, q.keep_app).await,
    )))
}

#[derive(serde::Deserialize)]
struct RollbackQuery {
    deployment: Option<i64>,
}

async fn rollback_app(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<RollbackQuery>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(
        rollback(&ctx, role, &slug, q.deployment).await,
    )))
}

/// `domains` is required, like `domain`: a typo must not clear them.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NewDomains {
    domains: Vec<String>,
}

async fn put_domains(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Body(d): Body<NewDomains>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(
        set_domains(&ctx, role, &slug, &d.domains).await,
    )))
}

async fn list_backups(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, false).await {
        return Ok(r);
    }
    Ok(send(answer(backups(&ctx, &slug).await)))
}

async fn back_up(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(backup_now(&ctx, role, &slug).await)))
}

async fn restore_backup(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(id): Path<i64>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(restore(&ctx, role, id).await)))
}

async fn link_database(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<ScopeQuery>,
    Body(l): Body<Link>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(link(&ctx, role, &slug, q.app, l).await)))
}

async fn list_projects(State(ctx): State<AppContext>, headers: HeaderMap) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, false).await {
        return Ok(r);
    }
    Ok(send(answer(projects_list(&ctx).await)))
}

#[derive(serde::Deserialize)]
struct PageQuery {
    page: Option<u64>,
    per_page: Option<u64>,
}

async fn list_deployments(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Query(q): Query<PageQuery>,
) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, false).await {
        return Ok(r);
    }
    Ok(send(answer(
        deployments_list(&ctx, &slug, q.page, q.per_page).await,
    )))
}

#[derive(serde::Deserialize)]
struct NewImport {
    #[serde(default)]
    url: String,
    #[serde(default)]
    key: String,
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
        import_dump(&ctx, role, &slug, &i.url, &i.key).await,
    )))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NewCopy {
    source: String,
    target: String,
    #[serde(default)]
    replace: bool,
}

async fn start_copy(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Body(c): Body<NewCopy>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(
        import_copy(&ctx, role, &c.source, &c.target, c.replace).await,
    )))
}

/// The PostgreSQL and Redis containers on `server` (this one for `None`)
/// that Roolify does not manage, to adopt in place.
pub(crate) async fn adopt_candidates(
    ctx: &AppContext,
    role: Role,
    server: Option<i64>,
) -> Result<Reply> {
    if let Some(r) = import_refusal(role) {
        return Ok(r);
    }
    match crate::adopt::candidates(ctx, server).await {
        Ok(c) => Ok((StatusCode::OK, json!({"candidates": c}))),
        Err(e) => Ok(fail(StatusCode::BAD_GATEWAY, e.to_string())),
    }
}

/// Adopt `container` on `server` as the database component `name` of `app`.
pub(crate) async fn adopt_database(
    ctx: &AppContext,
    role: Role,
    server: Option<i64>,
    container: &str,
    app: &str,
    name: &str,
) -> Result<Reply> {
    if let Some(r) = import_refusal(role) {
        return Ok(r);
    }
    let group = match app_to_join(ctx, app).await? {
        Ok(app) => app,
        Err(r) => return Ok(r),
    };
    Ok(
        match crate::adopt::adopt(ctx, server, container, &group, name).await? {
            Ok(app) => {
                super::audit::target(format!("{container} -> {}", app.slug));
                (
                    StatusCode::CREATED,
                    json!({"app": {"slug": app.slug, "id": app.id}}),
                )
            }
            Err(why) => fail(StatusCode::UNPROCESSABLE_ENTITY, why),
        },
    )
}

#[derive(serde::Deserialize)]
struct ServerQuery {
    server: Option<i64>,
}

async fn list_adopt_candidates(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Query(q): Query<ServerQuery>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, false).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(adopt_candidates(&ctx, role, q.server).await)))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct NewAdoption {
    #[serde(default)]
    server: Option<i64>,
    container: String,
    #[serde(default)]
    app: String,
    #[serde(default)]
    name: String,
}

async fn start_adoption(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Body(a): Body<NewAdoption>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(
        adopt_database(&ctx, role, a.server, &a.container, &a.app, &a.name).await,
    )))
}

/// The request body is the dump: it streams to disk, never past the limit.
async fn upload_import(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    body: axum::body::Body,
) -> Result<Response> {
    use futures_util::StreamExt;
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    let reply = async {
        let app = match import_target(&ctx, role, &slug).await? {
            Ok(a) => a,
            Err(r) => return Ok(r),
        };
        let mut job = crate::dump_import::Import::begin(
            &ctx,
            &app,
            crate::dump_import::Source::Upload("via the API".into()),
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
        let failed = received.as_ref().err().map(crate::dump_import::message);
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

/// The user behind the request's token, which [`authorized`] has checked.
pub(crate) async fn token_owner(ctx: &AppContext, headers: &HeaderMap) -> Result<Option<i64>> {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim)
    else {
        return Ok(None);
    };
    Ok(api_tokens::Entity::find()
        .filter(api_tokens::Column::TokenHash.eq(api_tokens::hash(token)))
        .one(&ctx.db)
        .await?
        .and_then(|t| t.user_id))
}

/// Why `role` may not import: it reads another platform's credentials and
/// makes projects, so only an Admin whose token reaches every project.
fn import_refusal(role: Role) -> Option<Reply> {
    (role < Role::Admin || crate::scope::current() != crate::scope::Access::All).then(|| {
        fail(
            StatusCode::FORBIDDEN,
            "importing needs an Admin token that reaches every project",
        )
    })
}

/// What to read, for `POST /api/coolify-leftovers`.
#[derive(serde::Deserialize, Default)]
pub(crate) struct LeftoversQuery {
    #[serde(default)]
    pub(crate) server: Option<i64>,
    #[serde(default)]
    pub(crate) url: String,
    #[serde(default)]
    pub(crate) token: String,
}

/// What Coolify leaves on a machine; reads only. The token, when given,
/// lists Coolify's scheduled backups for this call only.
pub(crate) async fn coolify_leftovers(
    ctx: &AppContext,
    role: Role,
    q: LeftoversQuery,
) -> Result<Reply> {
    if let Some(r) = import_refusal(role) {
        return Ok(r);
    }
    let backups = if q.token.trim().is_empty() {
        None
    } else {
        let read = match crate::import::coolify::base_url(&q.url) {
            Ok(base) => crate::import::coolify::backups(base, &q.token).await,
            Err(e) => Err(e),
        };
        match read {
            Ok(b) => Some(b),
            Err(e) => return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, e)),
        }
    };
    Ok(
        match crate::leftovers::report(ctx, q.server, backups).await {
            Ok(r) => (StatusCode::OK, json!(r)),
            Err(e) => fail(StatusCode::UNPROCESSABLE_ENTITY, e),
        },
    )
}

async fn read_leftovers(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Body(q): Body<LeftoversQuery>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    // Reads only; changes nothing.
    super::audit::skip();
    Ok(send(answer(coolify_leftovers(&ctx, role, q).await)))
}

/// What to read, for `POST /api/import-plans`.
#[derive(serde::Deserialize)]
pub(crate) struct NewPlan {
    #[serde(default)]
    pub(crate) source: String,
    #[serde(flatten)]
    pub(crate) fields: crate::import::Fields,
}

pub(crate) async fn import_plan(
    ctx: &AppContext,
    role: Role,
    owner: i64,
    p: NewPlan,
) -> Result<Reply> {
    if let Some(r) = import_refusal(role) {
        return Ok(r);
    }
    let Some(source) = crate::import::Source::parse(p.source.trim()) else {
        let known: Vec<&str> = crate::import::Source::ALL
            .iter()
            .map(|s| s.as_str())
            .collect();
        return Ok(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "{} is not a source Roolify imports from: {}",
                p.source.trim(),
                known.join(", ")
            ),
        ));
    };
    let plan = match crate::import::read(ctx, source, &p.fields).await? {
        Ok(plan) => plan,
        Err(why) => return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, why)),
    };
    // The databases apply can adopt in place, and on which server.
    let adoptable: Vec<Value> = crate::adopt::adoptable(ctx, &plan)
        .await
        .into_iter()
        .map(|(key, server)| json!({"key": key, "server": server}))
        .collect();
    let mut body = json!({
        "source": plan.source, "host": plan.host, "items": plan.items, "skipped": plan.skipped,
        "adoptable": adoptable,
    });
    body["id"] = json!(crate::import::keep(owner, plan));
    Ok((StatusCode::OK, body))
}

/// Which items of a plan to make, and where.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApplyPlan {
    pub(crate) keys: Vec<String>,
    #[serde(default)]
    pub(crate) server: Option<i64>,
    /// Keys of the plan's `adoptable` databases to adopt instead of making.
    #[serde(default)]
    pub(crate) adopt: Vec<String>,
    /// The App an item goes in, by key, when not the plan's.
    #[serde(default)]
    pub(crate) apps: std::collections::HashMap<String, String>,
}

pub(crate) async fn import_apply(
    ctx: &AppContext,
    role: Role,
    owner: i64,
    id: &str,
    a: ApplyPlan,
) -> Result<Reply> {
    if let Some(r) = import_refusal(role) {
        return Ok(r);
    }
    if let Some(server) = a.server {
        if crate::models::servers::Entity::find_by_id(server)
            .one(&ctx.db)
            .await?
            .is_none()
        {
            return Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, "no such server"));
        }
    }
    let Some(mut plan) = crate::import::take(owner, id) else {
        return Ok(fail(
            StatusCode::NOT_FOUND,
            "no such plan: a plan runs once and waits 30 minutes",
        ));
    };
    plan.assign(&a.apps);
    let (outcomes, _) = super::import::make(ctx, &plan, &a.keys, &a.adopt, a.server).await?;
    // As the panel does: Coolify keeps serving each App's domains until moved.
    crate::migrate::list_domains(ctx, &plan, &outcomes, a.server).await;
    Ok((StatusCode::OK, json!({"outcomes": outcomes})))
}

async fn new_import_plan(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Body(p): Body<NewPlan>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    // Reads another platform; makes nothing here.
    super::audit::skip();
    let owner = token_owner(&ctx, &headers).await?.ok_or(Error::NotFound)?;
    Ok(send(answer(import_plan(&ctx, role, owner, p).await)))
}

async fn apply_import_plan(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(plan): Path<String>,
    Body(a): Body<ApplyPlan>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    let owner = token_owner(&ctx, &headers).await?.ok_or(Error::NotFound)?;
    Ok(send(answer(
        import_apply(&ctx, role, owner, &plan, a).await,
    )))
}

async fn list_servers(State(ctx): State<AppContext>, headers: HeaderMap) -> Result<Response> {
    if let Err(r) = authorized(&ctx, &headers, false).await {
        return Ok(r);
    }
    Ok(send(answer(servers_list(&ctx).await)))
}

/// The spec is public: it describes calls, never data.
async fn spec() -> Response {
    Json(openapi()).into_response()
}

/// A request field: name, JSON type (`array` is a list of strings),
/// whether it is required, and what it means.
type Field = (&'static str, &'static str, bool, &'static str);

/// One API call: its route and what the OpenAPI spec says of it. The
/// router and `/api/openapi.json` are both built from [`ENDPOINTS`], so
/// neither can have a call the other lacks.
struct Endpoint {
    method: &'static str,
    path: &'static str,
    id: &'static str,
    summary: &'static str,
    /// The least token role it needs; `None`: no token at all.
    role: Option<Role>,
    query: &'static [Field],
    body: &'static [Field],
    /// The status of a success.
    ok: u16,
    route: fn() -> axum::routing::MethodRouter<AppContext>,
}

const DEV: Option<Role> = Some(Role::Developer);
const ANY: Option<Role> = Some(Role::Viewer);
const VARIABLES_OF_APP: Field = (
    "app",
    "boolean",
    false,
    "true for the App's variables, which every component of the App gets",
);

const ENDPOINTS: &[Endpoint] = &[
    Endpoint {
        method: "get",
        path: "/api/apps",
        id: "list_apps",
        summary: "List components: slug, kind, domain, current deployment",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(list_apps),
    },
    Endpoint {
        method: "post",
        path: "/api/apps",
        id: "create_app",
        summary: "Create an App with no components yet; add them with POST /api/components and POST /api/databases",
        role: DEV,
        query: &[],
        body: &[
            ("name", "string", true, "Lowercase letters, digits and dashes; also its slug"),
            ("project", "string", false, "A project slug; the default project without it"),
            ("environment", "string", false, "An environment of the project, by name; its first without it"),
        ],
        ok: 201,
        route: || post(create_app),
    },
    Endpoint {
        method: "post",
        path: "/api/components",
        id: "create_component",
        summary: "Add a component to an App, from an image or a Git repository. Deploy it next",
        role: DEV,
        query: &[],
        body: &[
            ("app", "string", true, "The App it belongs to, made with POST /api/apps"),
            ("name", "string", true, "Its name in the App. Its slug is `<app>-<name>`, or the App's slug when both names match"),
            ("image", "string", false, "A Docker image such as ghcr.io/acme/web:1.2; or give git_url"),
            ("git_url", "string", false, "A repository to build; SSH URLs get a deploy key, returned as deploy_key"),
            ("git_branch", "string", false, "The branch that deploys; main by default"),
            ("port", "integer", false, "The port the component listens on; needed for a public one"),
            ("domain", "string", false, "Its main domain"),
            ("domains", "array", false, "More domains, each a domain or a domain and path such as example.com/api"),
            ("health_path", "string", false, "An HTTP path the health check calls"),
            ("role", "string", false, "public (default), internal, worker or job"),
            ("command", "string", false, "Replaces the image's command"),
            ("server", "integer", false, "The server it runs on, from list_servers; 0 is the panel's host. Without it, where the App's newest component runs, or the panel's host in an empty App"),
        ],
        ok: 201,
        route: || post(create_component),
    },
    Endpoint {
        method: "delete",
        path: "/api/apps/{slug}",
        id: "delete_component",
        summary: "Delete a component: its containers, route, variables and history; volumes stay on the server",
        role: DEV,
        query: &[("keep_app", "boolean", false, "true keeps its App when this was its last component; without it the App goes too")],
        body: &[],
        ok: 200,
        route: || delete(delete_app),
    },
    Endpoint {
        method: "post",
        path: "/api/apps/{slug}/deploy",
        id: "deploy",
        summary: "Queue a deploy of a component, or with all=true (or an App slug) of every component of its App",
        role: DEV,
        query: &[("all", "boolean", false, "Deploy every component of the App")],
        body: &[],
        ok: 202,
        route: || post(deploy_app),
    },
    Endpoint {
        method: "post",
        path: "/api/apps/{slug}/rollback",
        id: "rollback",
        summary: "Serve an earlier successful deploy's image again, without a rebuild",
        role: DEV,
        query: &[(
            "deployment",
            "integer",
            false,
            "The deploy to go back to; the last successful one before the live one without it",
        )],
        body: &[],
        ok: 202,
        route: || post(rollback_app),
    },
    Endpoint {
        method: "get",
        path: "/api/deployments/{id}",
        id: "get_deployment",
        summary: "A deployment's status, source, commit, image, error, times and logs",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(read_deployment),
    },
    Endpoint {
        method: "post",
        path: "/api/deployments/{id}/cancel",
        id: "cancel_deployment",
        summary: "Cancel a queued deploy, or stop one still cloning or building",
        role: DEV,
        query: &[],
        body: &[],
        ok: 200,
        route: || post(cancel_deployment_call),
    },
    Endpoint {
        method: "get",
        path: "/api/components",
        id: "list_components",
        summary: "List components with their App, role, image, domain and port",
        role: ANY,
        query: &[("app", "string", false, "Only the components of this App slug")],
        body: &[],
        ok: 200,
        route: || get(list_components),
    },
    Endpoint {
        method: "get",
        path: "/api/apps/{slug}/variables",
        id: "list_variables",
        summary: "Variable names of a component or an App; values are never returned",
        role: ANY,
        query: &[VARIABLES_OF_APP],
        body: &[],
        ok: 200,
        route: || get(list_variables),
    },
    Endpoint {
        method: "put",
        path: "/api/apps/{slug}/variables",
        id: "set_variable",
        summary: "Set a variable; it applies on the next deploy",
        role: DEV,
        query: &[VARIABLES_OF_APP],
        body: &[
            ("key", "string", true, "Upper-case name, like DATABASE_URL"),
            ("value", "string", false, "The value, sealed at rest"),
        ],
        ok: 200,
        route: || put(put_variable),
    },
    Endpoint {
        method: "delete",
        path: "/api/apps/{slug}/variables/{key}",
        id: "delete_variable",
        summary: "Remove a variable; it applies on the next deploy",
        role: DEV,
        query: &[VARIABLES_OF_APP],
        body: &[],
        ok: 200,
        route: || delete(remove_variable),
    },
    Endpoint {
        method: "put",
        path: "/api/apps/{slug}/domain",
        id: "set_domain",
        summary: "Serve a public component on its main domain now; an empty domain removes it",
        role: DEV,
        query: &[],
        body: &[("domain", "string", true, "Like app.example.com, or empty")],
        ok: 200,
        route: || put(put_domain),
    },
    Endpoint {
        method: "put",
        path: "/api/apps/{slug}/domains",
        id: "set_domains",
        summary: "Replace a public component's More domains and serve them now; an empty list removes them",
        role: DEV,
        query: &[],
        body: &[(
            "domains",
            "array",
            true,
            "Up to 20, each a domain or a domain and path such as example.com/api",
        )],
        ok: 200,
        route: || put(put_domains),
    },
    Endpoint {
        method: "get",
        path: "/api/apps/{slug}/logs",
        id: "get_logs",
        summary: "The last lines a component's running containers printed, oldest first",
        role: DEV,
        query: &[("lines", "integer", false, "How many lines, 1 to 1000 (default 200)")],
        body: &[],
        ok: 200,
        route: || get(read_logs),
    },
    Endpoint {
        method: "post",
        path: "/api/apps/{slug}/start",
        id: "start",
        summary: "Start a stopped component's containers, without a deploy",
        role: DEV,
        query: &[],
        body: &[],
        ok: 202,
        route: || post(start),
    },
    Endpoint {
        method: "post",
        path: "/api/apps/{slug}/stop",
        id: "stop",
        summary: "Stop a component's containers; they stay stopped until started or deployed",
        role: DEV,
        query: &[],
        body: &[],
        ok: 202,
        route: || post(stop),
    },
    Endpoint {
        method: "post",
        path: "/api/apps/{slug}/restart",
        id: "restart",
        summary: "Restart a component's containers, without a rebuild or deploy",
        role: DEV,
        query: &[],
        body: &[],
        ok: 202,
        route: || post(restart),
    },
    Endpoint {
        method: "get",
        path: "/api/apps/{slug}/backups",
        id: "list_backups",
        summary: "A component's backup schedule and its last ten backups, newest first",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(list_backups),
    },
    Endpoint {
        method: "post",
        path: "/api/apps/{slug}/backups",
        id: "backup_now",
        summary: "Back up a component now, to the bucket set in Settings; follow it with list_backups",
        role: DEV,
        query: &[],
        body: &[],
        ok: 202,
        route: || post(back_up),
    },
    Endpoint {
        method: "post",
        path: "/api/backups/{id}/restore",
        id: "restore_backup",
        summary: "Put a backup back into its component, replacing its data; answers once done",
        role: DEV,
        query: &[],
        body: &[],
        ok: 200,
        route: || post(restore_backup),
    },
    Endpoint {
        method: "post",
        path: "/api/apps/{slug}/import",
        id: "import_dump",
        summary: "Load a database dump into a Postgres, MySQL, MariaDB or MongoDB component, inside its container, from an https URL on a public address or a file in the backup storage: plain SQL, pg_dump -Fc or mongodump --archive, gzipped or not. Runs in the background; read it at the returned URL",
        role: DEV,
        query: &[],
        body: &[
            ("url", "string", false, "An https URL whose host resolves only to public addresses; no redirect is followed"),
            ("key", "string", false, "Or a file's path in the backup storage; a Roolify backup of another component opens with the panel's key"),
        ],
        ok: 202,
        route: || post(start_import),
    },
    Endpoint {
        method: "post",
        path: "/api/apps/{slug}/import/upload",
        id: "upload_dump",
        summary: "The same as import_dump, with the dump as the raw request body (application/octet-stream), streamed to disk up to the import limit",
        role: DEV,
        query: &[],
        body: &[],
        ok: 202,
        route: || post(upload_import).layer(axum::extract::DefaultBodyLimit::disable()),
    },
    Endpoint {
        method: "get",
        path: "/api/imports/{id}",
        id: "get_import",
        summary: "A dump import's status, error and log. Needs a Developer token: a database's errors can quote its data",
        role: DEV,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(get_import),
    },
    Endpoint {
        method: "get",
        path: "/api/adopt-candidates",
        id: "adopt_candidates",
        summary: "The running PostgreSQL and Redis containers on a server that Roolify does not manage (Coolify's, say): container, engine, version, volumes and networks. Needs an Admin token that reaches every project",
        role: Some(Role::Admin),
        query: &[("server", "integer", false, "A server's id; this server without it")],
        body: &[],
        ok: 200,
        route: || get(list_adopt_candidates),
    },
    Endpoint {
        method: "post",
        path: "/api/adoptions",
        id: "adopt_database",
        summary: "Adopt a running PostgreSQL or Redis container in place as a database component: nothing restarts, no data moves, it keeps its networks. Its credentials are read from its environment once and stored sealed. Deploys of it are refused until released on its Overview. Needs an Admin token that reaches every project",
        role: Some(Role::Admin),
        query: &[],
        body: &[
            ("server", "integer", false, "A server's id; this server without it"),
            ("container", "string", true, "The container's name, from adopt_candidates"),
            ("app", "string", true, "The App it joins"),
            ("name", "string", false, "The component's name in `app`; after the container without it"),
        ],
        ok: 201,
        route: || post(start_adoption),
    },
    Endpoint {
        method: "post",
        path: "/api/import-copies",
        id: "import_copy",
        summary: "Copy the database in a container Roolify does not manage (Coolify's, say) into a database component of the same engine on the same server: the source's dump tool is piped into the target's restore tool through docker exec, with no file and nothing over the network; the source is only read. Runs in the background under the target's lock; read it at the returned URL. Needs an Admin token that reaches every project",
        role: Some(Role::Admin),
        query: &[],
        body: &[
            ("source", "string", true, "The source container's name, like Coolify's database uuid"),
            ("target", "string", true, "The database component's slug; it must be running and empty"),
            ("replace", "boolean", false, "Copy into a component that already holds data; if the copy stops early it may hold part of it"),
        ],
        ok: 202,
        route: || post(start_copy),
    },
    Endpoint {
        method: "post",
        path: "/api/coolify-leftovers",
        id: "coolify_leftovers",
        summary: "What Coolify leaves on the panel host or a server: its containers, the coolify network, /data/coolify, its key in root's authorized_keys (comment and fingerprint only) and its scheduled backups. The panel's own key is listed as in_use; a database's port proxy (<uuid>-proxy) is by_hand. Each item is in_use (Roolify still uses it), safe or by_hand; `warnings` lists databases Coolify backs up that Roolify does not. Removes nothing. Needs an Admin token that reaches every project. A token sent here is used for this read only",
        role: Some(Role::Admin),
        query: &[],
        body: &[
            ("server", "integer", false, "The server to read, from list_servers; this server when left out"),
            ("url", "string", false, "Coolify's address, to list its scheduled backups"),
            ("token", "string", false, "Coolify's API token; without it its backups are unknown"),
        ],
        ok: 200,
        route: || post(read_leftovers),
    },
    Endpoint {
        method: "post",
        path: "/api/import-plans",
        id: "import_plan",
        summary: "Read another platform and plan what Roolify would make of it: `items` to pick by `key`, what is `skipped` and why, and for Coolify the `adoptable` databases (key and server) whose container runs on a server Roolify reaches. Makes nothing; the plan waits 30 minutes for one apply. Needs an Admin token that reaches every project. A credential sent here is used for this read only",
        role: Some(Role::Admin),
        query: &[],
        body: &[
            ("source", "string", true, "coolify, dokploy, caprover, dokku or repo"),
            ("url", "string", false, "The platform's address, or the repository's Git URL"),
            ("token", "string", false, "Coolify's API token or Dokploy's API key"),
            ("password", "string", false, "CapRover's panel password"),
            ("otp", "string", false, "CapRover's one-time code, when its two-factor is on"),
            ("server", "integer", false, "Dokku: the server to read. Coolify: the server its Apps run on, so their sslip.io names for it stay as domains. From list_servers; this server when left out"),
            ("branch", "string", false, "repo: the branch; main when left out"),
        ],
        ok: 200,
        route: || post(new_import_plan),
    },
    Endpoint {
        method: "post",
        path: "/api/import-plans/{plan}/apply",
        id: "import_apply",
        summary: "Make the picked items of a plan, once: each comes back made, already (an earlier import made it) or failed with the reason. Nothing deploys. Needs the Admin token's owner that read the plan",
        role: Some(Role::Admin),
        query: &[],
        body: &[
            ("keys", "array", true, "The `key` of each item to make"),
            ("server", "integer", false, "Where the made components run, from list_servers; this server when left out"),
            ("apps", "object", false, "The App an item goes in, by its key, instead of the plan's `app`: one that exists, or a new one's name"),
            ("adopt", "array", false, "Keys from the plan's `adoptable` to adopt in place instead of making: the running container becomes the database, untouched"),
        ],
        ok: 200,
        route: || post(apply_import_plan),
    },
    Endpoint {
        method: "post",
        path: "/api/databases",
        id: "create_database",
        summary: "Create a database component with a volume and a generated password, and queue its first deploy",
        role: DEV,
        query: &[],
        body: &[
            ("app", "string", true, "The App it belongs to, made with POST /api/apps"),
            ("name", "string", true, "Its name in the App"),
            ("kind", "string", true, "postgres, mysql, mariadb, mongodb, redis, keydb, dragonfly or clickhouse"),
            ("image", "string", false, "The image to run; the engine's default without it"),
            ("server", "integer", false, "The server it runs on, from list_servers; 0 is the panel's host. Without it, where the App's newest component runs, or the panel's host in an empty App"),
        ],
        ok: 201,
        route: || post(create_database),
    },
    Endpoint {
        method: "post",
        path: "/api/apps/{slug}/link",
        id: "link_database",
        summary: "Write a database's connection URL, password included, as a sealed variable of a component (or with app=true, of its App); the value is never returned. It applies on the next deploy",
        role: DEV,
        query: &[VARIABLES_OF_APP],
        body: &[
            ("database", "string", true, "The database component's slug, in the same project. On another server than its reader, its public port must be open: the URL then goes through that server's address"),
            ("variable", "string", false, "The variable to write; DATABASE_URL by default"),
            ("overwrite", "boolean", false, "Replace the variable if it is set; without it a set variable answers 409"),
        ],
        ok: 200,
        route: || post(link_database),
    },
    Endpoint {
        method: "get",
        path: "/api/apps/{slug}/deployments",
        id: "list_deployments",
        summary: "A component's deploys, newest first, a page at a time; `has_more` says whether another page follows",
        role: ANY,
        query: &[
            ("page", "integer", false, "From 1 (default)"),
            ("per_page", "integer", false, "1 to 100 (default 20)"),
        ],
        body: &[],
        ok: 200,
        route: || get(list_deployments),
    },
    Endpoint {
        method: "get",
        path: "/api/projects",
        id: "list_projects",
        summary: "The projects, by slug and name, for create_app and create_database",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(list_projects),
    },
    Endpoint {
        method: "post",
        path: "/api/projects",
        id: "create_project",
        summary: "Create a project, with a production environment. Needs a token that reaches every project",
        role: DEV,
        query: &[],
        body: &[
            ("name", "string", true, "Its name"),
            ("slug", "string", false, "2 to 32 lowercase letters, digits or dashes; made from the name without it"),
            ("description", "string", false, "What it is for"),
        ],
        ok: 201,
        route: || post(resources::create_project),
    },
    Endpoint {
        method: "get",
        path: "/api/projects/{slug}",
        id: "get_project",
        summary: "A project and the names of its environments",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(resources::get_project),
    },
    Endpoint {
        method: "patch",
        path: "/api/projects/{slug}",
        id: "update_project",
        summary: "Change a project; a field left out stays",
        role: DEV,
        query: &[],
        body: &[
            ("name", "string", false, "Its name"),
            ("slug", "string", false, "Its slug; its URLs change with it"),
            ("description", "string", false, "What it is for; empty clears it"),
        ],
        ok: 200,
        route: || axum::routing::patch(resources::update_project),
    },
    Endpoint {
        method: "delete",
        path: "/api/projects/{slug}",
        id: "delete_project",
        summary: "Delete a project with no Apps, its environments and their variables. The default project stays",
        role: DEV,
        query: &[],
        body: &[],
        ok: 200,
        route: || delete(resources::delete_project),
    },
    Endpoint {
        method: "get",
        path: "/api/projects/{slug}/environments",
        id: "list_environments",
        summary: "A project's environments, the first one first",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(resources::list_environments),
    },
    Endpoint {
        method: "post",
        path: "/api/projects/{slug}/environments",
        id: "create_environment",
        summary: "Add an environment to a project",
        role: DEV,
        query: &[],
        body: &[
            ("name", "string", true, "2 to 32 lowercase letters, digits or dashes, such as staging"),
        ],
        ok: 201,
        route: || post(resources::create_environment),
    },
    Endpoint {
        method: "delete",
        path: "/api/projects/{slug}/environments/{name}",
        id: "delete_environment",
        summary: "Delete an environment with no Apps, and its variables. A project keeps at least one",
        role: DEV,
        query: &[],
        body: &[],
        ok: 200,
        route: || delete(resources::delete_environment),
    },
    Endpoint {
        method: "get",
        path: "/api/projects/{slug}/environments/{name}/variables",
        id: "list_environment_variables",
        summary: "The names of the variables every App in the environment gets; values are never returned",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(resources::list_environment_variables),
    },
    Endpoint {
        method: "put",
        path: "/api/projects/{slug}/environments/{name}/variables",
        id: "set_environment_variable",
        summary: "Set one variable of an environment; it applies on each App's next deploy",
        role: DEV,
        query: &[],
        body: &[
            ("key", "string", true, "Upper-case name, like DATABASE_URL"),
            ("value", "string", false, "The value; empty without it"),
        ],
        ok: 200,
        route: || put(resources::put_environment_variable),
    },
    Endpoint {
        method: "delete",
        path: "/api/projects/{slug}/environments/{name}/variables/{key}",
        id: "delete_environment_variable",
        summary: "Remove one variable of an environment; it applies on each App's next deploy",
        role: DEV,
        query: &[],
        body: &[],
        ok: 200,
        route: || delete(resources::delete_environment_variable),
    },
    Endpoint {
        method: "get",
        path: "/api/groups",
        id: "list_groups",
        summary: "The Apps, each with its project, environment and component slugs",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(resources::list_groups),
    },
    Endpoint {
        method: "get",
        path: "/api/groups/{slug}",
        id: "get_group",
        summary: "One App, with its project, environment and component slugs",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(resources::get_group),
    },
    Endpoint {
        method: "delete",
        path: "/api/groups/{slug}",
        id: "delete_group",
        summary: "Delete an App with no components left, and its variables",
        role: DEV,
        query: &[],
        body: &[],
        ok: 200,
        route: || delete(resources::delete_group),
    },
    Endpoint {
        method: "get",
        path: "/api/components/{slug}",
        id: "get_component",
        summary: "One component: its source, port, domains, health path, command, server and volumes",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(resources::get_component),
    },
    Endpoint {
        method: "patch",
        path: "/api/components/{slug}",
        id: "update_component",
        summary: "Change a component; a field left out stays and an empty one is cleared. Domains are served now, the rest on the next deploy",
        role: DEV,
        query: &[],
        body: &[
            ("image", "string", false, "A Docker image; only for a component made from one"),
            ("git_url", "string", false, "The repository; only for a component made from Git"),
            ("git_branch", "string", false, "The branch that deploys; only for a component made from Git"),
            ("port", "integer", false, "The port it listens on; 0 for none"),
            ("domain", "string", false, "Its main domain"),
            ("domains", "array", false, "All its other domains, each a domain or a domain and path such as example.com/api"),
            ("health_path", "string", false, "An HTTP path the health check calls"),
            ("role", "string", false, "public, internal, worker or job"),
            ("command", "string", false, "Replaces the image's command"),
        ],
        ok: 200,
        route: || axum::routing::patch(resources::update_component),
    },
    Endpoint {
        method: "get",
        path: "/api/components/{slug}/volumes",
        id: "list_volumes",
        summary: "A component's volumes",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(resources::list_volumes),
    },
    Endpoint {
        method: "post",
        path: "/api/components/{slug}/volumes",
        id: "add_volume",
        summary: "Add a volume to a component; it mounts on the next deploy",
        role: DEV,
        query: &[],
        body: &[
            ("name", "string", true, "1 to 32 lowercase letters, digits or dashes"),
            ("mount_path", "string", true, "Where it mounts, such as /data"),
        ],
        ok: 201,
        route: || post(resources::add_volume),
    },
    Endpoint {
        method: "delete",
        path: "/api/components/{slug}/volumes/{name}",
        id: "delete_volume",
        summary: "Stop mounting a volume from the next deploy on; its data stays in Docker",
        role: DEV,
        query: &[],
        body: &[],
        ok: 200,
        route: || delete(resources::delete_volume),
    },
    Endpoint {
        method: "post",
        path: "/api/compose",
        id: "apply_compose",
        summary: "Keep an App as a docker-compose.yml says, one component per service; deploys only what changed",
        role: DEV,
        query: &[],
        body: &[
            ("compose", "string", true, "The file's text. A top-level x-roolify gives project, app and environment; one in a service gives role, port, domain, domains, health_path, git_url, git_branch and server"),
            ("variables", "object", false, "Values for the ${NAME}s the file reads, sealed as the App's variables"),
            ("dry_run", "boolean", false, "true answers what would change and changes nothing"),
        ],
        ok: 200,
        route: || post(compose::apply_compose),
    },
    Endpoint {
        method: "get",
        path: "/api/servers",
        id: "list_servers",
        summary: "The servers a component can run on, besides the panel's host",
        role: ANY,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(list_servers),
    },
    Endpoint {
        method: "post",
        path: "/api/mcp",
        id: "mcp",
        summary: "The MCP server: one JSON-RPC 2.0 message per request, answered with JSON",
        role: ANY,
        query: &[],
        body: &[
            ("jsonrpc", "string", true, "2.0"),
            ("id", "integer", false, "The request id, a number or a string; none for a notification"),
            ("method", "string", true, "initialize, ping, tools/list or tools/call"),
            ("params", "object", false, "The method's parameters"),
        ],
        ok: 200,
        route: || post(super::mcp::rpc),
    },
    Endpoint {
        method: "get",
        path: "/api/openapi.json",
        id: "openapi",
        summary: "This OpenAPI 3.1 description of the API; no token needed",
        role: None,
        query: &[],
        body: &[],
        ok: 200,
        route: || get(spec),
    },
];

fn schema(ty: &str) -> Value {
    match ty {
        "array" => json!({"type": "array", "items": {"type": "string"}}),
        "object" => json!({"type": "object", "additionalProperties": {"type": "string"}}),
        t => json!({"type": t}),
    }
}

/// The OpenAPI 3.1 description of every call in [`ENDPOINTS`].
#[must_use]
pub fn openapi() -> Value {
    let mut paths = serde_json::Map::new();
    for e in ENDPOINTS {
        let mut params: Vec<Value> = e
            .path
            .split('{')
            .skip(1)
            .filter_map(|p| p.split_once('}'))
            .map(|(name, _)| {
                let ty = if name == "id" { "integer" } else { "string" };
                json!({"name": name, "in": "path", "required": true, "schema": schema(ty)})
            })
            .collect();
        params.extend(e.query.iter().map(|(name, ty, required, about)| {
            json!({"name": name, "in": "query", "required": required, "description": about, "schema": schema(ty)})
        }));
        let mut op = json!({
            "operationId": e.id,
            "summary": e.summary,
            "x-roolify-role": e.role.map(Role::as_str),
            "parameters": params,
            "responses": {
                e.ok.to_string(): {
                    "description": "Done",
                    "content": {"application/json": {"schema": {"type": "object"}}},
                },
                "default": {
                    "description": "Refused or failed; `error` says why",
                    "content": {"application/json": {"schema": {"$ref": "#/components/schemas/Error"}}},
                },
            },
        });
        if e.role.is_none() {
            op["security"] = json!([]);
        }
        if !e.body.is_empty() {
            let props: serde_json::Map<String, Value> = e
                .body
                .iter()
                .map(|(name, ty, _, about)| {
                    let mut s = schema(ty);
                    s["description"] = json!(about);
                    ((*name).to_string(), s)
                })
                .collect();
            let required: Vec<&str> = e.body.iter().filter(|f| f.2).map(|f| f.0).collect();
            op["requestBody"] = json!({
                "required": true,
                "content": {"application/json": {"schema": {
                    "type": "object", "properties": props, "required": required,
                }}},
            });
        }
        paths.entry(e.path.to_string()).or_insert_with(|| json!({}))[e.method] = op;
    }
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "Roolify API",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "Every call but this spec sends `Authorization: Bearer <token>`, made in Settings > API. A token acts with the lower of its role and its owner's; `x-roolify-role` names the least role a call needs.",
        },
        "security": [{"token": []}],
        "components": {
            "securitySchemes": {"token": {"type": "http", "scheme": "bearer"}},
            "schemas": {"Error": {
                "type": "object",
                "properties": {
                    "error": {"type": "string"},
                    "errors": {"type": "object", "description": "Why, by field, when a create or a save is refused"},
                },
                "required": ["error"],
            }},
        },
        "paths": paths,
    })
}

/// The new-token form, opened in the drawer from the API page. Once made,
/// it shows the token once, with no-store so no cache keeps it.
fn token_form(
    v: &Views,
    fresh: Option<(&str, &str)>,
    choices: &[Value],
    error: Option<&str>,
) -> Result<Response> {
    let status = if error.is_some() {
        StatusCode::UNPROCESSABLE_ENTITY
    } else {
        StatusCode::OK
    };
    let mut res = super::settings::form_page(
        v,
        "settings/token_new.html",
        "api",
        json!({
            "fresh_name": fresh.map(|f| f.0), "fresh_token": fresh.map(|f| f.1),
            "project_choices": choices, "scope_only": false,
        }),
        error,
        status,
    )?;
    if fresh.is_some() {
        res.headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    Ok(res)
}

async fn new_token(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let choices = super::members::project_choices(&ctx, &crate::scope::Access::All).await?;
    token_form(&v, None, &choices, None)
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
    let names: std::collections::HashMap<i64, String> =
        crate::models::_entities::projects::Entity::find()
            .all(&ctx.db)
            .await?
            .into_iter()
            .map(|p| (p.id, p.name))
            .collect();
    let rows: Vec<_> = tokens
        .iter()
        .map(|t| {
            json!({
                "id": t.id, "name": t.name, "role": t.role,
                "projects": match crate::scope::Access::parse(t.projects.as_deref()) {
                    crate::scope::Access::All => "All projects".to_string(),
                    crate::scope::Access::Only(ids) => ids
                        .iter()
                        .filter_map(|i| names.get(i).cloned())
                        .collect::<Vec<_>>()
                        .join(", "),
                },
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
    /// `all` or `only`; see `_scope.html`.
    #[serde(default)]
    scope: String,
    #[serde(default)]
    projects: Vec<i64>,
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    super::session::Member(me): super::session::Member,
    axum_extra::extract::Form(f): axum_extra::extract::Form<NewToken>,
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
    let all = super::members::project_choices(&ctx, &crate::scope::Access::All).await?;
    let access = match super::members::chosen(&ctx, &f.scope, &f.projects).await? {
        Ok(a) => a,
        Err(why) => return token_form(&v, None, &all, Some(why)),
    };
    let (_, token) =
        api_tokens::issue_scoped(&ctx.db, name, role, me.id, access.to_column()).await?;
    super::audit::target(name);
    token_form(&v, Some((name, &token)), &all, None)
}

async fn revoke(State(ctx): State<AppContext>, Path(id): Path<i64>) -> Result<Response> {
    if let Some(t) = api_tokens::Entity::find_by_id(id).one(&ctx.db).await? {
        super::audit::target(t.name);
    }
    api_tokens::Entity::delete_by_id(id).exec(&ctx.db).await?;
    format::redirect("/settings/api")
}

pub fn routes() -> Routes {
    ENDPOINTS
        .iter()
        .fold(Routes::new(), |r, e| r.add(e.path, (e.route)()))
        .add("/settings/api", get(show))
        .add("/settings/api/tokens", post(create))
        .add("/settings/api/tokens/new", get(new_token))
        .add("/settings/api/tokens/{id}/delete", post(revoke))
}
