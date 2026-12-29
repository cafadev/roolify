//! `POST /api/compose`: keep an App as a `docker-compose.yml` says, one
//! component per service. Applying the same file twice changes nothing;
//! an edited one deploys only the services it changed. Everything is
//! checked before the first change.

use std::collections::{BTreeMap, BTreeSet};

use loco_rs::prelude::*;
use sea_orm::ActiveValue;
use serde_json::{json, Value};

use super::{
    admin_only, answer, authorized, fail, locked,
    resources::{new_environment, new_project, NewProject},
    send, settings, write_variable, AppContext, Body, HeaderMap, NewApp, Owner, Reply, Role,
    StatusCode,
};
use crate::{
    deploy,
    models::{
        app_volumes,
        apps::{validate_slug, AppForm, FormErrors, Model as Component},
        env_vars, environments, groups,
        projects::{self, Model as Project},
        servers,
    },
    secrets::SecretKey,
    stack::{self, File, Service},
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Apply {
    /// The file's text.
    compose: String,
    /// Values for the `${NAME}`s it reads, sealed as the App's variables.
    #[serde(default)]
    variables: BTreeMap<String, String>,
    /// Say what would change, and change nothing.
    #[serde(default)]
    dry_run: bool,
}

/// What the last applied file gave each service, by name only: a line
/// that leaves the file leaves the component, and what was added in the
/// panel stays.
type Applied = BTreeMap<String, Given>;

#[derive(Default, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
struct Given {
    env: BTreeSet<String>,
    volumes: BTreeSet<String>,
    /// An apply began to change it and has not queued its deploy yet: one
    /// that was cut short leaves this for the next to finish.
    #[serde(default)]
    pending: bool,
}

/// Where the App goes: what is there, and what has to be made.
struct Target {
    project: Option<Project>,
    environment: Option<environments::Model>,
    app: Option<groups::Model>,
}

/// What applying one service changes.
struct Step<'a> {
    service: &'a Service,
    form: AppForm,
    now: Option<Component>,
    /// What changes, in the reader's words.
    fields: Vec<String>,
    env: Vec<(String, String)>,
    env_gone: Vec<String>,
    volumes: Vec<(String, String)>,
    volumes_gone: Vec<String>,
    /// Whether a field of the component's own row changes.
    row: bool,
    deploys: bool,
}

fn unprocessable(why: impl Into<String>) -> Reply {
    fail(StatusCode::UNPROCESSABLE_ENTITY, why)
}

/// A step's outcome, or the reply that ends the call.
type Checked<T> = Result<std::result::Result<T, Reply>>;

macro_rules! ok {
    ($e:expr) => {
        match $e {
            Ok(v) => v,
            Err(reply) => return Ok(reply),
        }
    };
}

pub(crate) async fn apply(ctx: &AppContext, role: Role, a: Apply) -> Result<Reply> {
    let file = match stack::read(&a.compose, &a.variables) {
        Ok(f) => f,
        Err(why) => return Ok(unprocessable(why)),
    };
    let target = ok!(target(ctx, &file).await?);
    let values = ok!(variables(ctx, role, &a, &file, &target).await?);
    let applied: Applied = target
        .app
        .as_ref()
        .and_then(|g| g.applied.as_deref())
        .and_then(|s| serde_json::from_str(s).ok())
        .unwrap_or_default();
    let mut steps = Vec::new();
    for s in &file.services {
        let step = plan(
            ctx,
            role,
            s,
            target.app.as_ref(),
            &applied,
            !values.is_empty(),
        )
        .await?;
        steps.push(ok!(step));
    }
    let not_in_file = left_out(ctx, &file, &applied, target.app.as_ref()).await?;
    let mut creates = Vec::new();
    if target.project.is_none() {
        let slug = file.project.as_deref().unwrap_or_default();
        creates.push(format!("project {slug}"));
    }
    if let (None, Some(e)) = (&target.environment, &file.environment) {
        creates.push(format!("environment {e}"));
    }
    if target.app.is_none() {
        creates.push(format!("App {}", file.app));
    }
    let mut report = json!({
        "app": file.app, "dry_run": a.dry_run, "creates": creates,
        "variables": values.keys().collect::<Vec<_>>(),
        "services": steps.iter().map(|s| described(&file.app, s)).collect::<Vec<_>>(),
        "not_in_file": not_in_file, "notes": file.notes,
    });

    let screen = role < Role::Admin;
    // A new App is checked before it is made, so a refusal leaves nothing.
    let joins = target.app.clone().unwrap_or_else(|| unsaved(&file.app));
    for s in &mut steps {
        s.form.group.clone_from(&joins.slug);
    }
    if let Some(refusal) = refusals(ctx, &steps, &joins, screen).await? {
        return Ok(refusal);
    }
    if a.dry_run {
        return Ok((StatusCode::OK, report));
    }
    let app = match &target.app {
        Some(app) => app.clone(),
        None => ok!(make(ctx, &file, &target).await?),
    };

    let mut applied = applied;
    for s in steps.iter().filter(|s| s.row || s.deploys) {
        let name = s.service.planned.name.clone();
        applied.entry(name).or_default().pending = true;
    }
    store(ctx, &app, &applied).await?;
    for (k, v) in &values {
        write_variable(ctx, &Owner::App(app.id), k, v).await?;
    }
    let mut to_deploy = Vec::new();
    for s in &steps {
        let c = match save(ctx, s, screen).await? {
            Ok(c) => c,
            // Taken by another request since the check above.
            Err(errors) => return Ok(refusal(&[(s.service, errors)])),
        };
        if s.deploys {
            to_deploy.push(c);
        }
    }
    // A whole new App swaps in together, once every service is up.
    let deployments = if target.app.is_none() {
        deploy::enqueue_group(ctx, app.id).await?.1
    } else {
        deploy::enqueue_added(ctx, to_deploy).await?
    };
    remember(ctx, &app, applied, &file).await?;
    let project = projects::Entity::find_by_id(app.project_id)
        .one(&ctx.db)
        .await?;
    let environment = match app.environment_id {
        Some(e) => environments::Entity::find_by_id(e).one(&ctx.db).await?,
        None => None,
    };
    report["project"] = json!(project.map(|p| p.slug));
    report["environment"] = json!(environment.map(|e| e.name));
    report["deployments"] = json!(deployments);
    Ok((StatusCode::OK, report))
}

/// The project, environment and App the file names, as far as they exist.
/// An App stays where it is: a file that puts it elsewhere is refused.
async fn target(ctx: &AppContext, file: &File) -> Checked<Target> {
    let access = crate::scope::current();
    let hidden = || Ok(Err(fail(StatusCode::NOT_FOUND, "not found")));
    let app = groups::find_by_slug(&ctx.db, &file.app).await?;
    if app.as_ref().is_some_and(|g| !access.allows(g.project_id)) {
        return hidden();
    }
    if app.as_ref().is_some_and(|g| g.preview_of.is_some()) {
        return Ok(Err(unprocessable(format!(
            "{} is a pull request's preview.",
            file.app
        ))));
    }
    let project = match (&file.project, &app) {
        (Some(slug), _) => Project::find_by_slug(&ctx.db, slug).await?,
        (None, app) => {
            let id = app.as_ref().map_or(projects::DEFAULT_ID, |g| g.project_id);
            projects::Entity::find_by_id(id).one(&ctx.db).await?
        }
    };
    if project.as_ref().is_some_and(|p| !access.allows(p.id)) {
        return hidden();
    }
    if project.is_none() && !crate::scope::may_create_project() {
        return hidden();
    }
    let environment = match (&project, &file.environment) {
        (Some(p), Some(name)) => environments::find(&ctx.db, p.id, name).await?,
        _ => None,
    };
    if let Some(g) = &app {
        if project.as_ref().map(|p| p.id) != Some(g.project_id) {
            let there = projects::Entity::find_by_id(g.project_id)
                .one(&ctx.db)
                .await?
                .map_or_else(String::new, |p| p.slug);
            return Ok(Err(unprocessable(format!(
                "The App {} is in the project {there}. Write that project in the file, or give this App another name.",
                file.app
            ))));
        }
        if file.environment.is_some() && environment.as_ref().map(|e| e.id) != g.environment_id {
            return Ok(Err(unprocessable(format!(
                "The App {} is in another environment. Move it in the panel, or give this App another name.",
                file.app
            ))));
        }
    }
    Ok(Ok(Target {
        project,
        environment,
        app,
    }))
}

/// The App variables to write: those sent whose value is new. Refused when
/// one the file reads is set nowhere, since a deploy would leave `${NAME}`
/// as written, or when the file reads no such name.
async fn variables(
    ctx: &AppContext,
    role: Role,
    a: &Apply,
    file: &File,
    target: &Target,
) -> Checked<BTreeMap<String, String>> {
    let in_images = stack::image_variables(&a.compose);
    let key = secret_key(ctx)?;
    let mut set: BTreeMap<String, Option<String>> = BTreeMap::new();
    let app = target.app.as_ref();
    let environment = match (app, &target.environment, &target.project) {
        (Some(g), ..) => g.environment_id,
        (None, Some(e), _) => Some(e.id),
        // The App will join the project's first one.
        (None, None, Some(p)) if file.environment.is_none() => {
            Some(environments::default_for(&ctx.db, p.id).await?.id)
        }
        _ => None,
    };
    if let Some(e) = environment {
        for v in environments::env(&ctx.db, e).await? {
            set.insert(v.key, None);
        }
    }
    if let Some(g) = app {
        for v in groups::env(&ctx.db, g.id).await? {
            set.insert(v.key, key.open(&v.value_sealed).ok());
        }
    }
    for name in a.variables.keys() {
        if !file.variables.contains_key(name) && !in_images.contains(name) {
            return Ok(Err(unprocessable(format!(
                "The file does not read the variable {name}."
            ))));
        }
    }
    let missing: Vec<&str> = file
        .variables
        .iter()
        .filter(|(name, needed)| {
            **needed
                && !a.variables.contains_key(*name)
                && !set.contains_key(*name)
                // The panel gives these to every container.
                && !name.starts_with("ROOLIFY_")
        })
        .map(|(name, _)| name.as_str())
        .collect();
    if !missing.is_empty() {
        return Ok(Err(unprocessable(format!(
            "Set these variables, which the file reads and nothing gives: {}. Send them as variables, or with `roolify up --env-file`.",
            missing.join(", ")
        ))));
    }
    let new: BTreeMap<String, String> = a
        .variables
        .iter()
        .filter(|(name, _)| file.variables.contains_key(*name))
        .filter(|(name, value)| set.get(*name).and_then(Option::as_ref) != Some(value))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();
    for name in new.keys() {
        if let Err(e) = env_vars::validate_key(name) {
            return Ok(Err(unprocessable(format!("{name}: {e}"))));
        }
    }
    if let (Some(g), false, true) = (app, new.is_empty(), role < Role::Admin) {
        if let Some(why) = admin_only(ctx, &Owner::App(g.id)).await? {
            return Ok(Err(fail(StatusCode::FORBIDDEN, why)));
        }
    }
    Ok(Ok(new))
}

fn secret_key(ctx: &AppContext) -> Result<SecretKey> {
    ctx.shared_store
        .get::<SecretKey>()
        .ok_or_else(|| Error::string("secret key missing"))
}

/// The form of `s`: the file's, over what the panel holds for `now`.
async fn form(
    ctx: &AppContext,
    s: &Service,
    now: Option<&Component>,
) -> Result<std::result::Result<AppForm, String>> {
    let before = now.map(Component::form).unwrap_or_default();
    let (p, own) = (&s.planned, &s.own);
    let server = match own.server.as_deref() {
        None => before.server.clone(),
        Some("") => Some(String::new()),
        Some(name) => {
            let all = servers::all(&ctx.db).await?;
            match all.iter().find(|x| x.name == name) {
                Some(x) => Some(x.id.to_string()),
                None => return Ok(Err(format!("no server is called {name}"))),
            }
        }
    };
    if let (Some(c), Some(_)) = (now, &own.server) {
        let same = server.as_deref().and_then(|s| s.parse().ok()) == c.server_id;
        if !same {
            return Ok(Err(
                "it already runs on another server, and a component does not move".into(),
            ));
        }
    }
    // Without a word about it under x-roolify, a component keeps the role
    // someone gave it in the panel.
    let said = own.role.is_some() || own.domain.is_some() || own.domains.is_some();
    let role = match now {
        Some(c) if !said => c.role.clone(),
        _ => p.role.as_str().into(),
    };
    let port = match p.port {
        0 => before.port.clone(),
        port => port.to_string(),
    };
    Ok(Ok(AppForm {
        source: if own.git_url.is_some() {
            "git"
        } else {
            "image"
        }
        .into(),
        image: p.image.clone(),
        git_url: own.git_url.clone().unwrap_or_default(),
        git_branch: own.git_branch.clone().unwrap_or(before.git_branch.clone()),
        name: p.name.clone(),
        role,
        port,
        command: p.command.clone().unwrap_or_default(),
        advanced: p.advanced.clone().unwrap_or_default(),
        domain: own.domain.clone().unwrap_or(before.domain.clone()),
        domains: own
            .domains
            .as_ref()
            .map_or(before.domains.clone(), |d| d.join("\n")),
        health_path: own
            .health_path
            .clone()
            .unwrap_or(before.health_path.clone()),
        server,
        ..before
    }))
}

/// What applying `s` does to the component of its name in App `app`.
async fn plan<'a>(
    ctx: &AppContext,
    role: Role,
    s: &'a Service,
    app: Option<&groups::Model>,
    applied: &Applied,
    shared_changed: bool,
) -> Checked<Step<'a>> {
    let name = s.planned.name.as_str();
    let no = |why: String| Ok(Err(unprocessable(format!("{name}: {why}"))));
    let now = match app {
        Some(g) => groups::components(&ctx.db, g.id)
            .await?
            .into_iter()
            .find(|c| c.name.as_deref() == Some(name)),
        None => None,
    };
    let form = match form(ctx, s, now.as_ref()).await? {
        Ok(f) => f,
        Err(why) => return no(why),
    };
    let mut step = Step {
        service: s,
        form,
        now: now.clone(),
        fields: Vec::new(),
        env: s.planned.env.clone(),
        env_gone: Vec::new(),
        volumes: s.planned.volumes.clone(),
        volumes_gone: Vec::new(),
        row: true,
        deploys: true,
    };
    if let Some((k, _)) = step.env.iter().find(|(k, _)| {
        k.is_empty() || k.contains(|c: char| c == '=' || c.is_whitespace() || c.is_control())
    }) {
        return no(format!("{k:?} is not a variable name"));
    }
    for (volume, path) in &step.volumes {
        let checked =
            app_volumes::validate_name(volume).and_then(|()| app_volumes::validate_mount(path));
        if let Err(e) = checked {
            return no(format!("volume {volume}: {e}"));
        }
    }
    let Some(c) = now else {
        return Ok(Ok(step));
    };
    if c.kind != "app" || c.adopted_container.is_some() {
        return no("a database or Compose service of the panel has this name".into());
    }
    if c.form().source != step.form.source {
        return no(format!(
            "it was made from another source ({}), which stays; delete it first or use another name",
            c.form().source
        ));
    }

    let given = applied.get(name).cloned().unwrap_or_default();
    let key = secret_key(ctx)?;
    let held: BTreeMap<String, Option<String>> = env_vars::for_app(&ctx.db, c.id)
        .await?
        .into_iter()
        .map(|v| (v.key, key.open(&v.value_sealed).ok()))
        .collect();
    step.env
        .retain(|(k, v)| held.get(k).and_then(Option::as_ref) != Some(v));
    step.env_gone = given
        .env
        .iter()
        .filter(|k| held.contains_key(*k) && !s.planned.env.iter().any(|(n, _)| n == *k))
        .cloned()
        .collect();
    let mounted = app_volumes::for_app(&ctx.db, c.id).await?;
    step.volumes_gone = mounted
        .iter()
        .filter(|v| {
            let kept = s
                .planned
                .volumes
                .iter()
                .any(|(n, p)| *n == v.name && *p == v.mount_path);
            // A volume the file mounts elsewhere now is mounted anew.
            let moved = s.planned.volumes.iter().any(|(n, _)| *n == v.name);
            !kept && (moved || given.volumes.contains(&v.name))
        })
        .map(|v| v.name.clone())
        .collect();
    step.volumes
        .retain(|(n, p)| !mounted.iter().any(|v| v.name == *n && v.mount_path == *p));
    if let Some((_, path)) = step.volumes.iter().find(|(_, p)| {
        mounted
            .iter()
            .any(|v| v.mount_path == *p && !step.volumes_gone.contains(&v.name))
    }) {
        return no(format!("another volume is already mounted on {path}"));
    }

    let mut routes = Vec::new();
    let settings = settings(ctx)?;
    let reserved = crate::routing::Reserved::load(&ctx.db, &settings).await?;
    let row = match step
        .form
        .validate_edit(&ctx.db, &reserved, &c, role < Role::Admin)
        .await
    {
        Ok(row) => row,
        Err(Ok(errors)) => return Ok(Err(refusal(&[(s, errors)]))),
        Err(Err(db)) => return Err(db.into()),
    };
    changed(&mut step.fields, "image", &row.image, &c.image);
    changed(&mut step.fields, "git_url", &row.git_url, &c.git_url);
    changed(
        &mut step.fields,
        "git_branch",
        &row.git_branch,
        &c.git_branch,
    );
    changed(&mut step.fields, "role", &row.role, &c.role);
    changed(&mut step.fields, "port", &row.port, &c.port);
    changed(&mut step.fields, "command", &row.command, &c.command);
    changed(&mut step.fields, "settings", &row.advanced, &c.advanced);
    changed(
        &mut step.fields,
        "health_path",
        &row.health_path,
        &c.health_path,
    );
    changed(&mut routes, "domain", &row.domain, &c.domain);
    changed(&mut routes, "domains", &row.domains, &c.domains);
    step.row = !step.fields.is_empty() || !routes.is_empty();
    let own = |k: &str| format!("variable {k}");
    step.fields.extend(step.env.iter().map(|(k, _)| own(k)));
    step.fields
        .extend(step.env_gone.iter().map(|k| own(k) + " (removed)"));
    step.fields
        .extend(step.volumes.iter().map(|(v, _)| format!("volume {v}")));
    step.fields.extend(
        step.volumes_gone
            .iter()
            .filter(|v| !step.volumes.iter().any(|(n, _)| n == *v))
            .map(|v| format!("volume {v} (removed)")),
    );
    step.deploys = !step.fields.is_empty()
        || shared_changed
        || given.pending
        || c.current_deployment_id.is_none();
    step.fields.extend(routes);
    if !step.fields.is_empty() || shared_changed {
        if let Some(r) = locked(role, &c) {
            return Ok(Err(r));
        }
    }
    Ok(Ok(step))
}

/// Note `name` when saving `to` changes `from`.
fn changed<T: PartialEq + Into<sea_orm::Value>>(
    fields: &mut Vec<String>,
    name: &str,
    to: &ActiveValue<T>,
    from: &T,
) {
    if matches!(to, ActiveValue::Set(v) if v != from) {
        fields.push(name.into());
    }
}

fn described(app: &str, s: &Step<'_>) -> Value {
    let name = &s.service.planned.name;
    json!({
        "name": name,
        "slug": s.now.as_ref().map_or_else(|| groups::component_slug(app, name), |c| c.slug.clone()),
        "change": match (&s.now, s.fields.is_empty()) {
            (None, _) => "create",
            (_, false) => "update",
            (_, true) => "none",
        },
        "fields": s.fields, "deploys": s.deploys,
    })
}

/// Components an earlier file made that this one does not name. They
/// stay: deleting one is asked for by itself.
async fn left_out(
    ctx: &AppContext,
    file: &File,
    applied: &Applied,
    app: Option<&groups::Model>,
) -> Result<Vec<String>> {
    let Some(g) = app else {
        return Ok(Vec::new());
    };
    Ok(groups::components(&ctx.db, g.id)
        .await?
        .into_iter()
        .filter_map(|c| c.name)
        .filter(|n| applied.contains_key(n))
        .filter(|n| !file.services.iter().any(|s| s.planned.name == *n))
        .collect())
}

/// Why the services cannot be saved, all of them at once; `None` when
/// they can.
async fn refusals(
    ctx: &AppContext,
    steps: &[Step<'_>],
    app: &groups::Model,
    screen: bool,
) -> Result<Option<Reply>> {
    if let Err(e) = validate_slug(&app.slug) {
        return Ok(Some(unprocessable(format!("app {}: {e}", app.slug))));
    }
    let reserved = crate::routing::Reserved::load(&ctx.db, &settings(ctx)?).await?;
    let mut bad = Vec::new();
    // `plan` checked the ones that are there.
    for s in steps.iter().filter(|s| s.now.is_none()) {
        match s.form.validate_in(&ctx.db, &reserved, screen, app).await {
            Ok(_) => {}
            Err(Ok(errors)) => bad.push((s.service, errors)),
            Err(Err(db)) => return Err(db.into()),
        }
    }
    Ok((!bad.is_empty()).then(|| refusal(&bad)))
}

fn refusal(bad: &[(&Service, FormErrors)]) -> Reply {
    let lines: Vec<String> = bad
        .iter()
        .flat_map(|(s, errors)| {
            errors
                .iter()
                .map(|(field, why)| format!("{}: {field}: {why}", s.planned.name))
        })
        .collect();
    let by_service: BTreeMap<&str, &FormErrors> = bad
        .iter()
        .map(|(s, errors)| (s.planned.name.as_str(), errors))
        .collect();
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({"error": lines.join("; "), "errors": by_service}),
    )
}

/// The App a file is about to make, to check its services against.
fn unsaved(slug: &str) -> groups::Model {
    let now = chrono::Utc::now().into();
    groups::Model {
        created_at: now,
        updated_at: now,
        id: 0,
        project_id: 0,
        name: slug.into(),
        slug: slug.into(),
        environment_id: None,
        clone_report: None,
        previews: false,
        previews_admin: false,
        preview_of: None,
        preview_number: None,
        preview_closing: false,
        applied: None,
    }
}

/// Make the App, and the project and environment it needs.
async fn make(ctx: &AppContext, file: &File, target: &Target) -> Checked<groups::Model> {
    let slug = match (&target.project, &file.project) {
        (Some(p), _) => p.slug.clone(),
        (None, slug) => slug.clone().unwrap_or_default(),
    };
    let mut reply = None;
    if target.project.is_none() {
        let new = NewProject {
            name: slug.clone(),
            slug: slug.clone(),
            description: String::new(),
        };
        let r = new_project(ctx, new).await?;
        if r.0 != StatusCode::CREATED {
            return Ok(Err(r));
        }
    }
    if let (None, Some(name)) = (&target.environment, &file.environment) {
        let there = match Project::find_by_slug(&ctx.db, &slug).await? {
            // A new project comes with one.
            Some(p) => environments::find(&ctx.db, p.id, name).await?.is_some(),
            None => false,
        };
        if !there {
            reply = Some(new_environment(ctx, &slug, name).await?).filter(refused);
        }
    }
    if reply.is_none() {
        let new = NewApp {
            name: file.app.clone(),
            project: slug.clone(),
            environment: file.environment.clone().unwrap_or_default(),
        };
        reply = Some(super::new_app(ctx, new).await?).filter(refused);
    }
    if let Some(reply) = reply {
        drop_places(ctx, &slug, file.environment.as_deref(), target).await?;
        return Ok(Err(reply));
    }
    groups::find_by_slug(&ctx.db, &file.app)
        .await?
        .ok_or(Error::NotFound)
        .map(Ok)
}

fn refused(r: &Reply) -> bool {
    r.0 != StatusCode::CREATED
}

/// Delete the project, or the environment, that `before` did not have.
async fn drop_places(
    ctx: &AppContext,
    project: &str,
    environment: Option<&str>,
    before: &Target,
) -> Result<()> {
    let Some(p) = Project::find_by_slug(&ctx.db, project).await? else {
        return Ok(());
    };
    // Each refuses to go while something else moved in meanwhile.
    if before.project.is_none() {
        let _ = projects::delete(&ctx.db, &p).await?;
    } else if let (None, Some(name)) = (&before.environment, environment) {
        if let Some(e) = environments::find(&ctx.db, p.id, name).await? {
            let _ = environments::delete(&ctx.db, &e).await?;
        }
    }
    Ok(())
}

/// Create or update the component of `s`.
async fn save(
    ctx: &AppContext,
    s: &Step<'_>,
    screen: bool,
) -> Result<std::result::Result<Component, FormErrors>> {
    let c = match &s.now {
        None => match crate::controllers::apps::create_component(ctx, &s.form, screen).await? {
            Ok(c) => c,
            Err(e) => return Ok(Err(e)),
        },
        Some(c) if s.row => {
            match crate::controllers::apps::save_component(ctx, c, &s.form, screen).await? {
                Ok(c) => c,
                Err(e) => return Ok(Err(e)),
            }
        }
        Some(c) => c.clone(),
    };
    for (k, v) in &s.env {
        write_variable(ctx, &Owner::Component(c.id), k, v).await?;
    }
    for k in &s.env_gone {
        env_vars::remove(&ctx.db, c.id, k).await?;
    }
    for v in &s.volumes_gone {
        app_volumes::remove(&ctx.db, c.id, v).await?;
    }
    for (name, path) in &s.volumes {
        if let Err(why) = app_volumes::add(&ctx.db, &c, name, path).await? {
            return Err(Error::BadRequest(why));
        }
    }
    Ok(Ok(c))
}

/// Keep what this file gave each service, for the next one. A service it
/// no longer names is kept, so it is pointed out until it is deleted.
async fn remember(
    ctx: &AppContext,
    app: &groups::Model,
    mut applied: Applied,
    file: &File,
) -> Result<()> {
    for s in &file.services {
        let names = |pairs: &[(String, String)]| pairs.iter().map(|(n, _)| n.clone()).collect();
        let given = Given {
            env: names(&s.planned.env),
            volumes: names(&s.planned.volumes),
            pending: false,
        };
        applied.insert(s.planned.name.clone(), given);
    }
    store(ctx, app, &applied).await
}

async fn store(ctx: &AppContext, app: &groups::Model, applied: &Applied) -> Result<()> {
    let row = groups::ActiveModel {
        id: ActiveValue::Unchanged(app.id),
        applied: Set(Some(serde_json::to_string(applied)?)),
        ..Default::default()
    };
    row.update(&ctx.db).await?;
    Ok(())
}

pub(super) async fn apply_compose(
    State(ctx): State<AppContext>,
    headers: HeaderMap,
    Body(a): Body<Apply>,
) -> Result<Response> {
    let role = match authorized(&ctx, &headers, true).await {
        Ok(role) => role,
        Err(r) => return Ok(r),
    };
    Ok(send(answer(apply(&ctx, role, a).await)))
}
