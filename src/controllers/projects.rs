//! Projects: folders of apps. The home of the panel.

use axum::http::{HeaderMap, StatusCode};
use loco_rs::prelude::*;

use crate::views::Views;
use sea_orm::{ColumnTrait, PaginatorTrait, QueryFilter, QueryOrder};
use serde::Deserialize;

use super::session::Member;
use crate::{
    models::{
        _entities::{apps, projects},
        apps::FormErrors,
        environments::{self, Model as Environment},
        projects::{Model as Project, ProjectForm, DEFAULT_ID},
    },
    settings::Settings,
    status::{self, AppState},
};

async fn project_or_404(ctx: &AppContext, slug: &str) -> Result<Project> {
    Project::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or(Error::NotFound)
}

/// Every project with its apps, by name.
///
/// # Errors
/// Database failure.
pub async fn with_apps(ctx: &AppContext) -> Result<Vec<(projects::Model, Vec<apps::Model>)>> {
    let list = projects::Entity::find()
        .filter(crate::scope::filter(projects::Column::Id))
        .order_by_asc(projects::Column::Name)
        .all(&ctx.db)
        .await?;
    let all = apps::Entity::find()
        .order_by_asc(apps::Column::Slug)
        .all(&ctx.db)
        .await?;
    Ok(list
        .into_iter()
        .map(|p| {
            let mine = all
                .iter()
                .filter(|a| a.project_id == p.id)
                .cloned()
                .collect();
            (p, mine)
        })
        .collect())
}

/// Project choices for a select, with `selected` marking one.
///
/// # Errors
/// Database failure.
pub async fn options(ctx: &AppContext, selected: i64) -> Result<Vec<serde_json::Value>> {
    let list = projects::Entity::find()
        .filter(crate::scope::filter(projects::Column::Id))
        .order_by_asc(projects::Column::Name)
        .all(&ctx.db)
        .await?;
    Ok(list
        .into_iter()
        .map(|p| serde_json::json!({"id": p.id, "name": p.name, "selected": p.id == selected}))
        .collect())
}

/// Which of a project's environments to show: `?env=staging`, the first
/// otherwise.
#[derive(Debug, Default, Deserialize)]
pub struct ViewQuery {
    pub env: Option<String>,
}

/// The environment `name` of project `p`, or its first one.
///
/// # Errors
/// Not found for an unknown name; database failure.
pub async fn environment_or_404(
    ctx: &AppContext,
    p: &Project,
    name: Option<&str>,
) -> Result<Environment> {
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(n) => environments::find(&ctx.db, p.id, n)
            .await?
            .ok_or(Error::NotFound),
        None => Ok(environments::default_for(&ctx.db, p.id).await?),
    }
}

/// Where an app on `server` (`None`: the panel host) answers; see
/// [`crate::proxy::app_url`].
pub fn address(
    a: &apps::Model,
    settings: &Settings,
    server: Option<&crate::models::servers::Model>,
) -> Option<String> {
    if a.role() != crate::models::apps::Role::Public || a.kind == "compose" {
        return None;
    }
    crate::proxy::app_url(a, settings, server)
}

/// The data behind a tile grid: the whole panel, or one environment of
/// one project.
async fn tiles(
    ctx: &AppContext,
    only: Option<(&Project, &Environment)>,
) -> Result<serde_json::Value> {
    let env = only.map(|(_, e)| e);
    let only = only.map(|(p, _)| p);
    let deps = crate::deploy::Deps::from_ctx(ctx)?;
    let servers_by_id = status::servers_by_id(&ctx.db).await?;
    let settings = ctx
        .shared_store
        .get::<Settings>()
        .ok_or_else(|| Error::string("settings missing"))?;
    let groups = with_apps(ctx).await?;
    let in_env: Option<Vec<i64>> = match env {
        Some(e) => Some(
            crate::models::groups::Entity::find()
                .filter(crate::models::groups::Column::EnvironmentId.eq(e.id))
                .all(&ctx.db)
                .await?
                .into_iter()
                .map(|g| g.id)
                .collect(),
        ),
        None => None,
    };
    let here: Vec<apps::Model> = groups
        .iter()
        .filter(|(p, _)| only.is_none_or(|o| o.id == p.id))
        .flat_map(|(_, a)| a.clone())
        .filter(|a| {
            in_env
                .as_ref()
                .is_none_or(|ids| a.group_id.is_some_and(|g| ids.contains(&g)))
        })
        .collect();
    // A project page checks only its own apps; the overview checks them all.
    let states = status::states_everywhere(&deps, &here).await?;
    let row = |a: &apps::Model| {
        let s = states.get(&a.id);
        let project = groups
            .iter()
            .find(|(p, _)| p.id == a.project_id)
            .map(|(p, _)| p.name.as_str());
        serde_json::json!({
            "app": a, "project": project, "status": s, "address": address(a, &settings, status::server_of(&servers_by_id, a)),
            "state": s.map(|s| s.state), "deploying": s.and_then(|s| s.deploying),
        })
    };
    let accents: Vec<_> = here
        .iter()
        .filter(|a| {
            states
                .get(&a.id)
                .is_some_and(|s| s.deploying.is_some() || s.state == AppState::Down)
        })
        .map(row)
        .collect();
    let projects: Vec<_> = groups
        .iter()
        .map(|(p, a)| {
            let up = a
                .iter()
                .filter(|a| states.get(&a.id).is_some_and(|s| s.state == AppState::Up))
                .count();
            let of = |a: &apps::Model| states.get(&a.id);
            let down = a
                .iter()
                .filter(|a| of(a).is_some_and(|s| s.state == AppState::Down))
                .count();
            let deploying = a
                .iter()
                .filter(|a| of(a).is_some_and(|s| s.deploying.is_some()))
                .count();
            // The newest deploy of any of its components.
            let latest = a
                .iter()
                .filter_map(|a| of(a).and_then(|s| s.latest.clone()))
                .max_by_key(|l| l.id);
            serde_json::json!({
                "project": p, "up": up, "down": down, "deploying": deploying, "latest": latest,
                "apps": a.iter().map(row).collect::<Vec<_>>(),
            })
        })
        .collect();
    let summary = status::summary(&ctx.db, &states).await?;
    let gauges = match only {
        None => {
            crate::metrics::gauges(
                &ctx.db,
                None,
                chrono::Utc::now().timestamp(),
                crate::metrics::host_capacity(&settings).map(|(_, d)| d),
            )
            .await?
        }
        Some(_) => Vec::new(),
    };
    let ids: Vec<i64> = here.iter().map(|a| a.id).collect();
    let servers = match only {
        None => Some(on_servers(ctx, &gauges, &settings).await?),
        Some(_) => None,
    };
    let metric_alerts: Vec<_> = crate::alerts::open(&ctx.db)
        .await?
        .into_iter()
        .filter(|a| match a.app_id {
            Some(id) => ids.contains(&id),
            // Panel-wide alerts (servers, backups) only for whoever
            // reaches every project.
            None => only.is_none() && crate::scope::current() == crate::scope::Access::All,
        })
        .collect();
    // A project lists Apps; an App of one opens its component directly.
    let group_rows = match env {
        Some(e) => app_rows(ctx, e, &here, &states, &settings, &servers_by_id).await?,
        None => Vec::new(),
    };
    // A switcher only once there is something to switch to.
    let envs = match only {
        Some(p) => environments::for_project(&ctx.db, p.id).await?,
        None => Vec::new(),
    };
    let (envs, env_q) = if envs.len() > 1 {
        let first = envs.first().map(|e| e.id);
        let q = env
            .filter(|e| Some(e.id) != first)
            .map(|e| format!("env={}", e.name))
            .unwrap_or_default();
        (envs, q)
    } else {
        (Vec::new(), String::new())
    };
    Ok(serde_json::json!({
        "app_groups": group_rows,
        "gauges": gauges,
        "servers": servers.as_ref().map(|s| &s.cards),
        "runs_on": servers.as_ref().map(|s| &s.by_project),
        "metric_alerts": metric_alerts,
        "down_by_cause": status::down_by_cause(&accents),
        "accents": accents,
        "projects": projects,
        "apps": here.iter().map(row).collect::<Vec<_>>(),
        "summary": summary,
        "project": only,
        "is_default": only.is_some_and(|p| p.id == DEFAULT_ID),
        "environment": env,
        "environments": envs,
        "env_q": env_q,
    }))
}

/// The panel host's name wherever a server is named.
const THIS_SERVER: &str = "This server";

/// The name of the server component `a` runs on.
pub(super) fn server_name<'a>(
    servers: &'a std::collections::HashMap<i64, crate::models::servers::Model>,
    a: &apps::Model,
) -> &'a str {
    status::server_of(servers, a).map_or(THIS_SERVER, |s| s.name.as_str())
}

/// The servers as the Projects page shows them.
struct OnServers {
    cards: Vec<serde_json::Value>,
    /// The names of the servers each project's services run on, by its id;
    /// the panel host first.
    by_project: std::collections::HashMap<String, Vec<String>>,
}

/// Every server with the services on it, the panel host first. It counts
/// only those the caller reaches, and tells what the panel last recorded: nothing
/// here connects to a server.
async fn on_servers(
    ctx: &AppContext,
    gauges: &[crate::metrics::Gauge],
    settings: &Settings,
) -> Result<OnServers> {
    use crate::models::{_entities::alerts, servers};
    let list = apps::Entity::find()
        .filter(crate::scope::filter(apps::Column::ProjectId))
        .all(&ctx.db)
        .await?;
    // The servers with an open out-of-reach alert; `None` is the panel host.
    let lost: Vec<Option<i64>> = alerts::Entity::find()
        .filter(alerts::Column::ResolvedAt.is_null())
        .filter(alerts::Column::Metric.eq(crate::health::UNREACHABLE))
        .all(&ctx.db)
        .await?
        .into_iter()
        .map(|a| a.subject_id)
        .collect();
    let mut by_project: std::collections::HashMap<String, Vec<String>> =
        std::collections::HashMap::new();
    let mut card = |id: Option<i64>, name: &str, address: Option<String>| {
        let here: Vec<_> = list.iter().filter(|a| a.server_id == id).collect();
        let projects: std::collections::BTreeSet<i64> = here.iter().map(|a| a.project_id).collect();
        for p in &projects {
            by_project
                .entry(p.to_string())
                .or_default()
                .push(name.to_string());
        }
        serde_json::json!({
            "name": name, "address": address, "services": here.len(), "projects": projects.len(),
            "lost": lost.contains(&id),
        })
    };
    let mut own = card(
        None,
        THIS_SERVER,
        settings.public_ip.map(|ip| ip.to_string()),
    );
    own["own"] = true.into();
    own["state"] = match gauges.first() {
        None => "unread",
        Some(g) if g.stale => "stale",
        Some(_) => "ok",
    }
    .into();
    let mut cards = vec![own];
    for s in servers::all(&ctx.db).await? {
        let mut c = card(Some(s.id), &s.name, Some(s.host.clone()));
        c["state"] = s.status.into();
        c["checked"] = s
            .checked_at
            .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
            .into();
        cards.push(c);
    }
    Ok(OnServers { cards, by_project })
}

/// One row per App of an environment: a state dot per component, its
/// public address, the newest deploy of any component, and whether the
/// environment's variables changed since.
async fn app_rows(
    ctx: &AppContext,
    env: &Environment,
    here: &[apps::Model],
    states: &std::collections::HashMap<i64, status::AppStatus>,
    settings: &Settings,
    servers: &std::collections::HashMap<i64, crate::models::servers::Model>,
) -> Result<Vec<serde_json::Value>> {
    let list = crate::models::groups::Entity::find()
        .filter(crate::models::groups::Column::EnvironmentId.eq(env.id))
        .order_by_asc(crate::models::groups::Column::Name)
        .all(&ctx.db)
        .await?;
    let stale = environments::needs_redeploy(&ctx.db, env).await?;
    Ok(list
        .into_iter()
        .map(|g| {
            let members: Vec<&apps::Model> =
                here.iter().filter(|a| a.group_id == Some(g.id)).collect();
            let dots: Vec<_> = members
                .iter()
                .map(|a| {
                    let s = states.get(&a.id);
                    serde_json::json!({
                        "name": a.name.clone().unwrap_or_else(|| a.slug.clone()),
                        "state": s.map(|s| s.state), "deploying": s.and_then(|s| s.deploying),
                        // For the map: where the component is, and how it is reached.
                        "slug": a.slug, "role": a.role, "kind": a.kind, "port": a.port,
                        "schedule": a.schedule, "image": a.image,
                        "git": a.git_url, "branch": a.git_branch,
                        "address": address(a, settings, status::server_of(servers, a)),
                        "server": server_name(servers, a),
                        "latest": s.and_then(|s| s.latest.clone()),
                        "why": s.and_then(|s| s.why.clone()),
                    })
                })
                .collect();
            let on: std::collections::BTreeSet<Option<i64>> =
                members.iter().map(|a| a.server_id).collect();
            serde_json::json!({
                "servers": on.len(),
                "group": g, "dots": dots, "redeploy": stale.contains(&g.id),
            })
        })
        .collect())
}

fn form_view(
    v: &Views,
    form: &ProjectForm,
    errors: &FormErrors,
    status: StatusCode,
) -> Result<Response> {
    let html = format::render().view(
        v,
        "projects/new.html",
        data!({"form": form, "errors": errors}),
    )?;
    Ok((status, html).into_response())
}

async fn index(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let data = tiles(&ctx, None).await?;
    format::render().view(&v, "projects/index.html", data)
}

async fn index_tiles(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
) -> Result<Response> {
    let data = tiles(&ctx, None).await?;
    format::render().view(&v, "projects/_overview_tiles.html", data)
}

async fn project_tiles(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Query(q): Query<ViewQuery>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    let e = environment_or_404(&ctx, &p, q.env.as_deref()).await?;
    let data = tiles(&ctx, Some((&p, &e))).await?;
    format::render().view(&v, "projects/_project_tiles.html", data)
}

/// Why a member limited to some projects cannot create one.
const SCOPED_NO_NEW: &str =
    "You reach only some projects, so you cannot create one. Ask an admin of this panel.";

async fn new(ViewEngine(v): ViewEngine<Views>) -> Result<Response> {
    if !crate::scope::may_create_project() {
        return Ok(super::session::forbidden_because(SCOPED_NO_NEW));
    }
    form_view(
        &v,
        &ProjectForm::default(),
        &FormErrors::new(),
        StatusCode::OK,
    )
}

async fn create(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    headers: HeaderMap,
    Form(form): Form<ProjectForm>,
) -> Result<Response> {
    if !crate::scope::may_create_project() {
        return Ok(super::session::forbidden_because(SCOPED_NO_NEW));
    }
    match form.validate(&ctx.db, None).await {
        Ok(row) => {
            let p = row.insert(&ctx.db).await?;
            super::navigate(&headers, &format!("/projects/{}", p.slug))
        }
        Err(Ok(errors)) => form_view(&v, &form, &errors, StatusCode::UNPROCESSABLE_ENTITY),
        Err(Err(db)) => Err(db.into()),
    }
}

/// What the project's Settings page shows besides the project itself.
struct SettingsState<'a> {
    form: &'a ProjectForm,
    errors: &'a FormErrors,
    notice: Option<&'a str>,
    status: StatusCode,
    /// The environment name as typed and why it was refused.
    env_refused: Option<(&'a str, String)>,
}

async fn settings_view(
    ctx: &AppContext,
    v: &Views,
    project: &Project,
    s: SettingsState<'_>,
) -> Result<Response> {
    let envs = environments::for_project(&ctx.db, project.id).await?;
    let (env_name, env_error) = s.env_refused.unzip();
    let html = format::render().view(
        v,
        "projects/settings.html",
        data!({
            "project": project, "section": "settings",
            "is_default": project.id == DEFAULT_ID,
            "form": s.form, "errors": s.errors, "notice": s.notice,
            "environments": envs, "env_name": env_name, "env_error": env_error,
        }),
    )?;
    Ok((s.status, html).into_response())
}

fn form_of(p: &Project) -> ProjectForm {
    ProjectForm {
        name: p.name.clone(),
        slug: p.slug.clone(),
        description: p.description.clone().unwrap_or_default(),
    }
}

/// A project's Apps, as a map of their components.
async fn show(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    Query(q): Query<ViewQuery>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    let e = environment_or_404(&ctx, &p, q.env.as_deref()).await?;
    let mut data = tiles(&ctx, Some((&p, &e))).await?;
    data["section"] = serde_json::json!("apps");
    format::render().view(&v, "projects/show.html", data)
}

async fn settings(
    ViewEngine(v): ViewEngine<Views>,
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    let form = form_of(&p);
    let state = SettingsState {
        form: &form,
        errors: &FormErrors::new(),
        notice: None,
        status: StatusCode::OK,
        env_refused: None,
    };
    settings_view(&ctx, &v, &p, state).await
}

/// The project's name, slug and description on a page of its own, which
/// its Settings page opens in the drawer.
fn edit_page(
    v: &Views,
    p: &Project,
    form: &ProjectForm,
    errors: &FormErrors,
    status: StatusCode,
) -> Result<Response> {
    let html = format::render().view(
        v,
        "projects/edit.html",
        data!({"project": p, "form": form, "errors": errors, "section": "settings"}),
    )?;
    Ok((status, html).into_response())
}

async fn edit(
    ViewEngine(v): ViewEngine<Views>,
    State(ctx): State<AppContext>,
    Path(slug): Path<String>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    edit_page(&v, &p, &form_of(&p), &FormErrors::new(), StatusCode::OK)
}

async fn update(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(form): Form<ProjectForm>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    match form.validate(&ctx.db, Some(p.id)).await {
        Ok(mut row) => {
            row.id = sea_orm::ActiveValue::Unchanged(p.id);
            let saved = row.update(&ctx.db).await?;
            // Settings opens over the project, so saving goes back to it.
            super::navigate(&headers, &format!("/projects/{}", saved.slug))
        }
        Err(Ok(errors)) => edit_page(&v, &p, &form, &errors, StatusCode::UNPROCESSABLE_ENTITY),
        Err(Err(db)) => Err(db.into()),
    }
}

async fn delete(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    headers: HeaderMap,
) -> Result<Response> {
    use sea_orm::{ColumnTrait, QueryFilter};
    let p = project_or_404(&ctx, &slug).await?;
    // An App with no services still belongs to the project.
    let count = crate::models::groups::Entity::find()
        .filter(crate::models::groups::Column::ProjectId.eq(p.id))
        .count(&ctx.db)
        .await?;
    let refusal = if p.id == DEFAULT_ID {
        Some("New apps land in the default project, so it cannot be deleted.")
    } else if count > 0 {
        Some("Move or delete its apps first.")
    } else {
        None
    };
    if let Some(why) = refusal {
        let form = form_of(&p);
        let state = SettingsState {
            form: &form,
            errors: &FormErrors::new(),
            notice: Some(why),
            status: StatusCode::UNPROCESSABLE_ENTITY,
            env_refused: None,
        };
        return settings_view(&ctx, &v, &p, state).await;
    }
    let envs: Vec<i64> = environments::for_project(&ctx.db, p.id)
        .await?
        .iter()
        .map(|e| e.id)
        .collect();
    crate::models::_entities::environment_env_vars::Entity::delete_many()
        .filter(crate::models::_entities::environment_env_vars::Column::EnvironmentId.is_in(envs))
        .exec(&ctx.db)
        .await?;
    environments::Entity::delete_many()
        .filter(environments::Column::ProjectId.eq(p.id))
        .exec(&ctx.db)
        .await?;
    projects::Entity::delete_by_id(p.id).exec(&ctx.db).await?;
    super::navigate(&headers, "/projects")
}

/// The environment form: a name.
#[derive(Debug, Deserialize)]
pub struct EnvironmentForm {
    #[serde(default)]
    pub name: String,
}

async fn add_environment(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path(slug): Path<String>,
    headers: HeaderMap,
    Form(f): Form<EnvironmentForm>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    match environments::create(&ctx.db, p.id, &f.name).await {
        Ok(e) => super::navigate(&headers, &format!("/projects/{}?env={}", p.slug, e.name)),
        Err(Ok(why)) => {
            let form = form_of(&p);
            let state = SettingsState {
                form: &form,
                errors: &FormErrors::new(),
                notice: None,
                status: StatusCode::UNPROCESSABLE_ENTITY,
                env_refused: Some((f.name.trim(), why)),
            };
            settings_view(&ctx, &v, &p, state).await
        }
        Err(Err(db)) => Err(db.into()),
    }
}

async fn environment_view(
    ctx: &AppContext,
    p: &Project,
    e: &Environment,
) -> Result<serde_json::Value> {
    let env: Vec<_> = environments::env(&ctx.db, e.id)
        .await?
        .iter()
        .map(|r| super::apps::env_row(&r.key, &r.updated_at))
        .collect();
    Ok(serde_json::json!({
        "project": p, "environment": e, "section": "settings",
        "env": env, "env_base": format!("/projects/{}/environments/{}", p.slug, e.name),
        "env_title": format!("Variables of {}", e.name),
        // The same check guard_vars makes.
        "env_role": super::apps::role_for(environments::admin_only(&ctx.db, e.id).await?),
        "env_error": null, "env_key": "",
    }))
}

/// An environment's variables: every App in it receives them, under its
/// own.
async fn environment(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path((slug, name)): Path<(String, String)>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    let e = environment_or_404(&ctx, &p, Some(&name)).await?;
    let data = environment_view(&ctx, &p, &e).await?;
    format::render().view(&v, "projects/environment.html", data)
}

async fn environment_env_list(
    ctx: &AppContext,
    v: &Views,
    (p, e): (&Project, &Environment),
    status: StatusCode,
    error: Option<String>,
    typed_key: &str,
) -> Result<Response> {
    let mut data = environment_view(ctx, p, e).await?;
    data["env_error"] = serde_json::json!(error);
    data["env_key"] = serde_json::json!(typed_key);
    let html = format::render().view(v, "apps/_env_list.html", data)?;
    Ok((status, html).into_response())
}

/// The 403 page when an App in `e` runs an admin's Compose file as written
/// and `member` is not an admin: environment variables reach it too.
async fn guard_vars(
    ctx: &AppContext,
    e: &Environment,
    member: &Member,
) -> Result<Option<Response>> {
    if member.require(crate::models::users::Role::Admin).is_ok() {
        return Ok(None);
    }
    if environments::public_port_open(&ctx.db, e.id).await? {
        return Ok(Some(super::session::forbidden_because(
            super::session::PUBLIC_PORT_OPEN,
        )));
    }
    Ok(environments::admin_only(&ctx.db, e.id)
        .await?
        .then(super::session::forbidden))
}

async fn environment_env_upsert(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path((slug, name)): Path<(String, String)>,
    member: Member,
    Form(form): Form<super::apps::EnvForm>,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    let e = environment_or_404(&ctx, &p, Some(&name)).await?;
    if let Some(r) = guard_vars(&ctx, &e, &member).await? {
        return Ok(r);
    }
    let key = form.key.trim();
    if let Err(err) = crate::models::env_vars::validate_key(key) {
        let why = Some(err.to_string());
        return environment_env_list(
            &ctx,
            &v,
            (&p, &e),
            StatusCode::UNPROCESSABLE_ENTITY,
            why,
            key,
        )
        .await;
    }
    let sealed = ctx
        .shared_store
        .get::<crate::secrets::SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))?
        .seal(&form.value.replace("\r\n", "\n"));
    environments::env_upsert(&ctx.db, e.id, key, sealed).await?;
    environment_env_list(&ctx, &v, (&p, &e), StatusCode::OK, None, "").await
}

async fn environment_env_delete(
    State(ctx): State<AppContext>,
    ViewEngine(v): ViewEngine<Views>,
    Path((slug, name, key)): Path<(String, String, String)>,
    member: Member,
) -> Result<Response> {
    let p = project_or_404(&ctx, &slug).await?;
    let e = environment_or_404(&ctx, &p, Some(&name)).await?;
    if let Some(r) = guard_vars(&ctx, &e, &member).await? {
        return Ok(r);
    }
    environments::env_remove(&ctx.db, e.id, &key).await?;
    environment_env_list(&ctx, &v, (&p, &e), StatusCode::OK, None, "").await
}

async fn root() -> Result<Response> {
    format::redirect("/projects")
}

pub fn routes() -> Routes {
    Routes::new()
        .add("/", get(root))
        .add("/tiles", get(index_tiles))
        .add("/projects", get(index))
        .add("/projects", post(create))
        .add("/projects/new", get(new))
        .add("/projects/{slug}", get(show))
        .add("/projects/{slug}", post(update))
        .add("/projects/{slug}/settings", get(settings))
        .add("/projects/{slug}/edit", get(edit))
        .add("/projects/{slug}/delete", post(delete))
        .add("/projects/{slug}/tiles", get(project_tiles))
        .add("/projects/{slug}/environments", post(add_environment))
        .add("/projects/{slug}/environments/{name}", get(environment))
        .add(
            "/projects/{slug}/environments/{name}/env",
            post(environment_env_upsert),
        )
        .add(
            "/projects/{slug}/environments/{name}/env/{key}",
            axum::routing::delete(environment_env_delete),
        )
}
