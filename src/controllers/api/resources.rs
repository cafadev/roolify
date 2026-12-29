//! Projects, environments, Apps, components and volumes, each made, read,
//! changed and deleted on its own: what Terraform or Pulumi need to keep a
//! panel as written.

use loco_rs::prelude::*;
use sea_orm::{QueryFilter, QueryOrder};
use serde_json::{json, Value};

use super::{
    answer, authorized, component_or_404, described, fail, locked, reached, refused,
    remove_variable_of, send, set_variable_of, variables_of, Body, HeaderMap, NewVariable, Owner,
    Reply, Role, StatusCode,
};
use crate::models::{
    _entities::app_groups,
    app_volumes, apps as components,
    environments::{self, Model as Environment},
    groups,
    projects::{self, Model as Project, ProjectForm},
};

/// What a lookup found, or the reply that says it is not there.
type Found<T> = Result<std::result::Result<T, Reply>>;

/// Unwrap a [`Found`], or answer with its reply.
macro_rules! found {
    ($e:expr) => {
        match $e.await? {
            Ok(v) => v,
            Err(reply) => return Ok(reply),
        }
    };
}

async fn project(ctx: &AppContext, slug: &str) -> Found<Project> {
    Ok(Project::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "no such project")))
}

async fn environment(ctx: &AppContext, slug: &str, name: &str) -> Found<(Project, Environment)> {
    let p = match project(ctx, slug).await? {
        Ok(p) => p,
        Err(r) => return Ok(Err(r)),
    };
    Ok(environments::find(&ctx.db, p.id, name)
        .await?
        .map(|e| (p, e))
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "no such environment")))
}

async fn project_json(ctx: &AppContext, p: &Project) -> Result<Value> {
    let envs: Vec<String> = environments::for_project(&ctx.db, p.id)
        .await?
        .into_iter()
        .map(|e| e.name)
        .collect();
    Ok(json!({"project": {
        "slug": p.slug, "name": p.name, "description": p.description, "environments": envs,
    }}))
}

/// A new project. Without a slug, its name makes one.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NewProject {
    pub(super) name: String,
    #[serde(default)]
    pub(super) slug: String,
    #[serde(default)]
    pub(super) description: String,
}

pub(crate) async fn new_project(ctx: &AppContext, p: NewProject) -> Result<Reply> {
    if !crate::scope::may_create_project() {
        return Ok(fail(
            StatusCode::FORBIDDEN,
            "this token reaches only some projects, so it cannot create one",
        ));
    }
    let slug = match p.slug.trim() {
        "" => crate::import::slugify(&p.name, 32),
        s => s.to_string(),
    };
    let form = ProjectForm {
        name: p.name,
        slug,
        description: p.description,
    };
    save_project(ctx, &form, None).await
}

/// What changes in a project; a field left out stays.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ProjectPatch {
    name: Option<String>,
    slug: Option<String>,
    description: Option<String>,
}

/// Save `form` as a new project, or as project `id`.
async fn save_project(ctx: &AppContext, form: &ProjectForm, id: Option<i64>) -> Result<Reply> {
    let mut row = match form.validate(&ctx.db, id).await {
        Ok(row) => row,
        Err(Ok(errors)) => return Ok(refused(&errors)),
        Err(Err(db)) => return Err(db.into()),
    };
    let (status, saved) = if let Some(id) = id {
        row.id = sea_orm::ActiveValue::Unchanged(id);
        (StatusCode::OK, row.update(&ctx.db).await?)
    } else {
        (StatusCode::CREATED, row.insert(&ctx.db).await?)
    };
    Ok((status, project_json(ctx, &saved).await?))
}

async fn read_project(ctx: &AppContext, slug: &str) -> Result<Reply> {
    let p = found!(project(ctx, slug));
    Ok((StatusCode::OK, project_json(ctx, &p).await?))
}

async fn patch_project(ctx: &AppContext, slug: &str, patch: ProjectPatch) -> Result<Reply> {
    let p = found!(project(ctx, slug));
    let before = p.form();
    let form = ProjectForm {
        name: patch.name.unwrap_or(before.name),
        slug: patch.slug.unwrap_or(before.slug),
        description: patch.description.unwrap_or(before.description),
    };
    save_project(ctx, &form, Some(p.id)).await
}

async fn drop_project(ctx: &AppContext, slug: &str) -> Result<Reply> {
    let p = found!(project(ctx, slug));
    Ok(match projects::delete(&ctx.db, &p).await? {
        Ok(()) => (StatusCode::OK, json!({"deleted": {"slug": p.slug}})),
        Err(why) => fail(StatusCode::UNPROCESSABLE_ENTITY, why),
    })
}

fn environment_json(p: &Project, e: &Environment) -> Value {
    json!({"name": e.name, "project": p.slug})
}

async fn environments_list(ctx: &AppContext, slug: &str) -> Result<Reply> {
    let p = found!(project(ctx, slug));
    let rows: Vec<Value> = environments::for_project(&ctx.db, p.id)
        .await?
        .iter()
        .map(|e| environment_json(&p, e))
        .collect();
    Ok((StatusCode::OK, json!({"environments": rows})))
}

pub(crate) async fn new_environment(ctx: &AppContext, slug: &str, name: &str) -> Result<Reply> {
    let p = found!(project(ctx, slug));
    match environments::create(&ctx.db, p.id, name).await {
        Ok(e) => Ok((
            StatusCode::CREATED,
            json!({"environment": environment_json(&p, &e)}),
        )),
        Err(Ok(why)) => Ok(fail(StatusCode::UNPROCESSABLE_ENTITY, why)),
        Err(Err(db)) => Err(db.into()),
    }
}

async fn drop_environment(ctx: &AppContext, slug: &str, name: &str) -> Result<Reply> {
    let (p, e) = found!(environment(ctx, slug, name));
    Ok(match environments::delete(&ctx.db, &e).await? {
        Ok(()) => (StatusCode::OK, json!({"deleted": environment_json(&p, &e)})),
        Err(why) => fail(StatusCode::UNPROCESSABLE_ENTITY, why),
    })
}

/// An App, not its components' settings: those are read one by one.
async fn app_json(ctx: &AppContext, g: &groups::Model) -> Result<Value> {
    let project = projects::Entity::find_by_id(g.project_id)
        .one(&ctx.db)
        .await?;
    let environment = match g.environment_id {
        Some(e) => environments::Entity::find_by_id(e).one(&ctx.db).await?,
        None => None,
    };
    let members: Vec<String> = reached(ctx, &Owner::App(g.id))
        .await?
        .into_iter()
        .map(|c| c.slug)
        .collect();
    Ok(json!({
        "slug": g.slug, "name": g.name, "project": project.map(|p| p.slug),
        "environment": environment.map(|e| e.name), "components": members,
    }))
}

async fn group(ctx: &AppContext, slug: &str) -> Found<groups::Model> {
    Ok(groups::find_by_slug(&ctx.db, slug)
        .await?
        .ok_or_else(|| fail(StatusCode::NOT_FOUND, "no such app")))
}

/// The Apps, previews aside: a pull request makes those, not a person.
async fn groups_list(ctx: &AppContext) -> Result<Reply> {
    let mut rows = Vec::new();
    for g in app_groups::Entity::find()
        .filter(crate::scope::filter(app_groups::Column::ProjectId))
        .filter(app_groups::Column::PreviewOf.is_null())
        .order_by_asc(app_groups::Column::Slug)
        .all(&ctx.db)
        .await?
    {
        rows.push(app_json(ctx, &g).await?);
    }
    Ok((StatusCode::OK, json!({"apps": rows})))
}

async fn read_group(ctx: &AppContext, slug: &str) -> Result<Reply> {
    let g = found!(group(ctx, slug));
    Ok((StatusCode::OK, json!({"app": app_json(ctx, &g).await?})))
}

async fn drop_group(ctx: &AppContext, slug: &str) -> Result<Reply> {
    let g = found!(group(ctx, slug));
    if !groups::components(&ctx.db, g.id).await?.is_empty() {
        return Ok(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "delete its components first",
        ));
    }
    groups::delete_if_empty(&ctx.db, g.id).await?;
    Ok((StatusCode::OK, json!({"deleted": {"slug": g.slug}})))
}

async fn volumes_json(ctx: &AppContext, c: &components::Model) -> Result<Vec<Value>> {
    Ok(app_volumes::for_app(&ctx.db, c.id)
        .await?
        .iter()
        .map(|v| json!({"name": v.name, "mount_path": v.mount_path}))
        .collect())
}

async fn component_json(ctx: &AppContext, c: &components::Model) -> Result<Value> {
    let mut out = described(ctx, c).await?;
    out["volumes"] = json!(volumes_json(ctx, c).await?);
    Ok(out)
}

pub(crate) async fn read_component(ctx: &AppContext, slug: &str) -> Result<Reply> {
    let c = found!(component_or_404(ctx, slug));
    Ok((
        StatusCode::OK,
        json!({"component": component_json(ctx, &c).await?}),
    ))
}

/// What changes in a component; a field left out stays, and an empty one
/// is cleared. Its App, name, server and source stay as it was made.
#[derive(serde::Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct ComponentPatch {
    image: Option<String>,
    git_url: Option<String>,
    git_branch: Option<String>,
    /// 0 for none.
    port: Option<u16>,
    domain: Option<String>,
    domains: Option<Vec<String>>,
    health_path: Option<String>,
    role: Option<String>,
    command: Option<String>,
}

/// Change component `slug` as its Settings page does: domains are served
/// now, the rest applies on the next deploy.
pub(crate) async fn patch_component(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    patch: ComponentPatch,
) -> Result<Reply> {
    let c = found!(component_or_404(ctx, slug));
    if let Some(r) = locked(role, &c) {
        return Ok(r);
    }
    let before = c.form();
    let git = patch.git_url.is_some() || patch.git_branch.is_some();
    if (patch.image.is_some() && before.source != "image") || (git && before.source != "git") {
        return Ok(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            format!(
                "{slug} keeps the source it was made with ({}); make another component to change it",
                before.source
            ),
        ));
    }
    let form = components::AppForm {
        image: patch.image.unwrap_or(before.image),
        git_url: patch.git_url.unwrap_or(before.git_url),
        git_branch: patch.git_branch.unwrap_or(before.git_branch),
        port: match patch.port {
            Some(0) => String::new(),
            Some(p) => p.to_string(),
            None => before.port,
        },
        domain: patch.domain.unwrap_or(before.domain),
        domains: patch.domains.map_or(before.domains, |d| d.join("\n")),
        health_path: patch.health_path.unwrap_or(before.health_path),
        role: patch.role.unwrap_or(before.role),
        command: patch.command.unwrap_or(before.command),
        ..before
    };
    match crate::controllers::apps::save_component(ctx, &c, &form, role < Role::Admin).await? {
        Ok(after) => Ok((
            StatusCode::OK,
            json!({
                "component": component_json(ctx, &after).await?,
                "notices": components::routing_notices(&c, &after),
                "applies": "on the next deploy; domains now",
            }),
        )),
        Err(errors) => Ok(refused(&errors)),
    }
}

async fn volumes_list(ctx: &AppContext, slug: &str) -> Result<Reply> {
    let c = found!(component_or_404(ctx, slug));
    Ok((
        StatusCode::OK,
        json!({"volumes": volumes_json(ctx, &c).await?}),
    ))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewVolume {
    name: String,
    mount_path: String,
}

pub(crate) async fn new_volume(
    ctx: &AppContext,
    role: Role,
    slug: &str,
    name: &str,
    mount_path: &str,
) -> Result<Reply> {
    let c = found!(component_or_404(ctx, slug));
    if let Some(r) = locked(role, &c) {
        return Ok(r);
    }
    if c.kind == "compose" {
        return Ok(fail(
            StatusCode::UNPROCESSABLE_ENTITY,
            "a Compose file declares its own volumes",
        ));
    }
    Ok(
        match app_volumes::add(&ctx.db, &c, name, mount_path).await? {
            Ok(v) => (
                StatusCode::CREATED,
                json!({
                    "volume": {"name": v.name, "mount_path": v.mount_path},
                    "applies": "on the next deploy",
                }),
            ),
            Err(why) => fail(StatusCode::UNPROCESSABLE_ENTITY, why),
        },
    )
}

/// Stop mounting volume `name`. Its data stays in Docker.
async fn drop_volume(ctx: &AppContext, role: Role, slug: &str, name: &str) -> Result<Reply> {
    let c = found!(component_or_404(ctx, slug));
    if let Some(r) = locked(role, &c) {
        return Ok(r);
    }
    Ok(if app_volumes::remove(&ctx.db, c.id, name).await? {
        (
            StatusCode::OK,
            json!({"deleted": {"name": name}, "applies": "on the next deploy; its data stays in Docker"}),
        )
    } else {
        fail(StatusCode::NOT_FOUND, "no such volume")
    })
}

/// The caller's role, or the refusal to send back.
macro_rules! role {
    ($ctx:expr, $headers:expr, $write:expr) => {
        match authorized(&$ctx, &$headers, $write).await {
            Ok(role) => role,
            Err(r) => return Ok(r),
        }
    };
}

pub(super) async fn create_project(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Body(p): Body<NewProject>,
) -> Result<Response> {
    role!(ctx, headers, true);
    Ok(send(answer(new_project(&ctx, p).await)))
}

pub(super) async fn get_project(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    role!(ctx, headers, false);
    Ok(send(answer(read_project(&ctx, &slug).await)))
}

pub(super) async fn update_project(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Body(p): Body<ProjectPatch>,
) -> Result<Response> {
    role!(ctx, headers, true);
    Ok(send(answer(patch_project(&ctx, &slug, p).await)))
}

pub(super) async fn delete_project(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    role!(ctx, headers, true);
    Ok(send(answer(drop_project(&ctx, &slug).await)))
}

pub(super) async fn list_environments(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    role!(ctx, headers, false);
    Ok(send(answer(environments_list(&ctx, &slug).await)))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NewEnvironment {
    name: String,
}

pub(super) async fn create_environment(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Body(e): Body<NewEnvironment>,
) -> Result<Response> {
    role!(ctx, headers, true);
    Ok(send(answer(new_environment(&ctx, &slug, &e.name).await)))
}

pub(super) async fn delete_environment(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path((slug, name)): Path<(String, String)>,
) -> Result<Response> {
    role!(ctx, headers, true);
    Ok(send(answer(drop_environment(&ctx, &slug, &name).await)))
}

pub(super) async fn list_environment_variables(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path((slug, name)): Path<(String, String)>,
) -> Result<Response> {
    role!(ctx, headers, false);
    let read = async {
        let (_, e) = found!(environment(&ctx, &slug, &name));
        variables_of(&ctx, &Owner::Environment(e.id)).await
    };
    Ok(send(answer(read.await)))
}

pub(super) async fn put_environment_variable(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path((slug, name)): Path<(String, String)>,
    Body(v): Body<NewVariable>,
) -> Result<Response> {
    let role = role!(ctx, headers, true);
    let write = async {
        let (_, e) = found!(environment(&ctx, &slug, &name));
        set_variable_of(&ctx, role, &Owner::Environment(e.id), &v.key, &v.value).await
    };
    Ok(send(answer(write.await)))
}

pub(super) async fn delete_environment_variable(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path((slug, name, key)): Path<(String, String, String)>,
) -> Result<Response> {
    let role = role!(ctx, headers, true);
    let write = async {
        let (_, e) = found!(environment(&ctx, &slug, &name));
        remove_variable_of(&ctx, role, &Owner::Environment(e.id), &key).await
    };
    Ok(send(answer(write.await)))
}

pub(super) async fn list_groups(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
) -> Result<Response> {
    role!(ctx, headers, false);
    Ok(send(answer(groups_list(&ctx).await)))
}

pub(super) async fn get_group(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    role!(ctx, headers, false);
    Ok(send(answer(read_group(&ctx, &slug).await)))
}

pub(super) async fn delete_group(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    role!(ctx, headers, true);
    Ok(send(answer(drop_group(&ctx, &slug).await)))
}

pub(super) async fn get_component(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    role!(ctx, headers, false);
    Ok(send(answer(read_component(&ctx, &slug).await)))
}

pub(super) async fn update_component(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Body(p): Body<ComponentPatch>,
) -> Result<Response> {
    let role = role!(ctx, headers, true);
    Ok(send(answer(patch_component(&ctx, role, &slug, p).await)))
}

pub(super) async fn list_volumes(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
) -> Result<Response> {
    role!(ctx, headers, false);
    Ok(send(answer(volumes_list(&ctx, &slug).await)))
}

pub(super) async fn add_volume(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path(slug): Path<String>,
    Body(v): Body<NewVolume>,
) -> Result<Response> {
    let role = role!(ctx, headers, true);
    Ok(send(answer(
        new_volume(&ctx, role, &slug, &v.name, &v.mount_path).await,
    )))
}

pub(super) async fn delete_volume(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Path((slug, name)): Path<(String, String)>,
) -> Result<Response> {
    let role = role!(ctx, headers, true);
    Ok(send(answer(drop_volume(&ctx, role, &slug, &name).await)))
}
