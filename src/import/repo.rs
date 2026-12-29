//! Import from a repository's PaaS files: Heroku's `app.json` and
//! `Procfile`, Render's `render.yaml`, Fly.io's `fly.toml` and Railway's
//! `railway.json` or `railway.toml`. The repository is cloned shallow with
//! the builder's own git, only those files at its root are read, and the
//! clone is removed. Values a platform generates become new secrets; values
//! it asks for become "set X before deploying" notes.
//!
//! Sources: devcenter.heroku.com/articles/app-json-schema and
//! /articles/procfile, render.com/docs/blueprint-spec,
//! fly.io/docs/reference/configuration, docs.railway.com/reference/config-as-code
//! and its schema at railway.com/railway.schema.json.

use std::{collections::BTreeMap, path::Path, time::Duration};

use serde::Deserialize;

use super::{slugify, variables, Item, Make, Plan, Skipped, Source, Var};
use crate::models::{apps, databases, environments};

/// The files read, at the repository root.
pub const FILES: [&str; 6] = [
    "app.json",
    "Procfile",
    "render.yaml",
    "fly.toml",
    "railway.json",
    "railway.toml",
];
/// Largest platform file read.
const MAX_FILE: u64 = 1 << 20;
/// How long the clone may take.
const CLONE_TIMEOUT: Duration = Duration::from_secs(120);

/// File name to its text.
pub type Files = BTreeMap<String, String>;

/// The plan for `branch` (empty: `main`) of `url`. An SSH URL clones with
/// the deploy key of the newest App that deploys it; an HTTPS one only
/// when the repository is public.
///
/// # Errors
/// `Ok(Err)` says in words what the form shows; `Err` is a panel failure.
pub async fn load(
    ctx: &loco_rs::app::AppContext,
    url: &str,
    branch: &str,
) -> loco_rs::Result<Result<Plan, String>> {
    use crate::models::_entities::apps::{Column, Entity};
    use sea_orm::{ColumnTrait, EntityTrait, QueryFilter, QueryOrder};
    let (url, branch) = (url.trim(), some(Some(branch)).unwrap_or("main"));
    if let Err(e) = apps::validate_git_url(url).and(apps::validate_branch(branch)) {
        return Ok(Err(e.to_string()));
    }
    let store = &ctx.shared_store;
    let missing = |what: &str| loco_rs::Error::string(&format!("{what} missing"));
    let secrets = store
        .get::<crate::secrets::SecretKey>()
        .ok_or_else(|| missing("secret key"))?;
    let settings = store
        .get::<crate::settings::Settings>()
        .ok_or_else(|| missing("settings"))?;
    let builder = store
        .get::<std::sync::Arc<dyn crate::builder::Builder>>()
        .ok_or_else(|| missing("builder"))?;
    let mut key = None;
    if apps::needs_key(url) {
        let holder = Entity::find()
            .filter(Column::GitUrl.eq(url))
            .filter(Column::DeployKey.is_not_null())
            .order_by_desc(Column::Id)
            .one(&ctx.db)
            .await?;
        let Some(sealed) = holder.and_then(|a| a.deploy_key) else {
            return Ok(Err(format!(
                "Roolify holds no deploy key for {url}: use the HTTPS URL of a public repository, or the URL of an App Roolify deploys."
            )));
        };
        key = Some(
            secrets
                .open(&sealed)
                .map_err(|_| loco_rs::Error::string("the deploy key could not be decrypted"))?,
        );
    }
    let work = settings
        .data_dir
        .join("builds")
        .join(format!("import-{}", uuid::Uuid::new_v4().simple()));
    Ok(
        match read(builder.as_ref(), &work, url, branch, key.as_deref()).await {
            Ok(files) => plan(url, branch, &files),
            Err(why) => Err(why),
        },
    )
}

/// Clone `branch` of `url` into `work` with `key` (a deploy key Roolify
/// already holds, for SSH URLs), read [`FILES`] and remove the clone.
///
/// # Errors
/// What went wrong, in words for the form.
pub async fn read(
    builder: &dyn crate::builder::Builder,
    work: &Path,
    url: &str,
    branch: &str,
    key: Option<&str>,
) -> Result<Files, String> {
    // ponytail: a full shallow clone bounded by time; a `--filter=blob:none`
    // partial clone would fetch only these files, if repo size ever matters.
    let cloned = tokio::time::timeout(
        CLONE_TIMEOUT,
        builder.checkout(url, branch, None, key, work, &|_| {}),
    )
    .await;
    let files = match cloned {
        Err(_) => Err(format!("Cloning {url} took over two minutes.")),
        Ok(Err(e)) => Err(format!("Could not clone {branch} of {url}: {e}")),
        Ok(Ok(_)) => read_files(&work.join("src")).await,
    };
    let _ = tokio::fs::remove_dir_all(work).await;
    files
}

/// [`FILES`] found in `root`: regular files only, so a symlink in the
/// repository never reads a file of the host.
async fn read_files(root: &Path) -> Result<Files, String> {
    let mut out = Files::new();
    for name in FILES {
        let Ok(meta) = tokio::fs::symlink_metadata(root.join(name)).await else {
            continue;
        };
        if !meta.is_file() {
            return Err(format!("{name} is not a plain file."));
        }
        if meta.len() > MAX_FILE {
            return Err(format!("{name} is larger than 1 MiB."));
        }
        let text = tokio::fs::read_to_string(root.join(name))
            .await
            .map_err(|_| format!("{name} is not UTF-8 text."))?;
        out.insert(name.to_string(), text);
    }
    Ok(out)
}

/// What the files describe, as a plan for `url` at `branch`.
///
/// # Errors
/// None of the files is there, or one does not parse.
pub fn plan(url: &str, branch: &str, files: &Files) -> Result<Plan, String> {
    let name = repo_name(url);
    let at = At {
        url,
        branch,
        project: slugify(&name, 32),
        project_name: name,
        environment: environments::DEFAULT_NAME.to_string(),
    };
    let mut out = Out::default();
    let file = |n: &str| files.get(n).map(String::as_str);
    if file("app.json").is_some() || file("Procfile").is_some() {
        heroku(&at, file("app.json"), file("Procfile"), &mut out)?;
    }
    if let Some(text) = file("render.yaml") {
        render(&at, text, &mut out)?;
    }
    if let Some(text) = file("fly.toml") {
        fly(&at, text, &mut out)?;
    }
    if let Some(text) = file("railway.json") {
        let r = serde_json::from_str(text)
            .map_err(|e| format!("railway.json is not valid JSON: {e}"))?;
        railway(&at, r, &mut out);
    } else if let Some(text) = file("railway.toml") {
        let r = toml::from_str(text)
            .map_err(|e| format!("railway.toml is not valid TOML: {}", e.message()))?;
        railway(&at, r, &mut out);
    }
    if out.items.is_empty() && out.skipped.is_empty() {
        return Err(format!(
            "{branch} has none of {} at its root.",
            FILES.join(", ")
        ));
    }
    Ok(Plan {
        source: Source::Repo,
        host: url.to_string(),
        items: out.items,
        skipped: out.skipped,
        plain_http: Vec::new(),
    })
}

/// Where the items land and what they build.
struct At<'a> {
    url: &'a str,
    branch: &'a str,
    project: String,
    project_name: String,
    environment: String,
}

#[derive(Default)]
struct Out {
    items: Vec<Item>,
    skipped: Vec<Skipped>,
}

impl Out {
    fn skip(&mut self, name: &str, reason: impl Into<String>) {
        self.skipped.push(Skipped {
            name: name.to_string(),
            reason: reason.into(),
        });
    }
}

/// One App or component to make.
struct Component {
    key: String,
    name: String,
    what: String,
    form: apps::AppForm,
    build: (String, String),
    vars: Vec<Var>,
    links: Vec<(String, String)>,
    notes: Vec<String>,
    joins: Option<String>,
}

impl Component {
    fn new(key: String, name: &str, form: apps::AppForm) -> Self {
        let what = if form.source == "image" {
            format!("Image {}", form.image)
        } else {
            format!("Git {} ({})", form.git_url, form.git_branch)
        };
        Self {
            key,
            name: name.to_string(),
            what,
            form,
            build: (String::new(), String::new()),
            vars: Vec::new(),
            links: Vec::new(),
            notes: Vec::new(),
            joins: None,
        }
    }

    /// A component of the App made from item `parent` (named
    /// `parent_name`), running its image.
    fn joining(key: String, name: &str, parent: (&str, &str), role: &str, command: &str) -> Self {
        let (parent, parent_name) = parent;
        let form = apps::AppForm {
            name: name.to_string(),
            role: role.to_string(),
            command: shell(command),
            ..Default::default()
        };
        Self {
            what: match command.trim() {
                "" => format!("{} running {parent_name}'s image", label(role)),
                c => format!("{} running {parent_name}'s image: {c}", label(role)),
            },
            joins: Some(parent.to_string()),
            ..Self::new(key, name, form)
        }
    }

    fn push(self, at: &At, out: &mut Out) {
        let (env, mut notes) = variables(self.vars);
        notes.splice(0..0, self.notes);
        let (domains, slug) = (routes(&self.form), slugify(&self.name, 29));
        out.items.push(Item {
            key: self.key,
            name: self.name,
            project: at.project.clone(),
            environment: at.environment.clone(),
            slug,
            what: self.what,
            domains,
            vars: env.len() + self.links.len(),
            notes,
            make: Make::App {
                form: Box::new(self.form),
                build: self.build,
                env,
                links: self.links,
            },
            project_name: at.project_name.clone(),
            app: String::new(),
            joins: self.joins,
            imported: None,
        });
    }
}

fn label(role: &str) -> &'static str {
    match role {
        "job" => "Job",
        "worker" => "Worker",
        "internal" => "Internal service",
        _ => "Web",
    }
}

fn routes(form: &apps::AppForm) -> Vec<String> {
    std::iter::once(form.domain.as_str())
        .chain(form.domains.lines())
        .filter(|d| !d.is_empty())
        .map(str::to_string)
        .collect()
}

/// A Git App of the imported repository, or of `repo` at `branch`.
fn git_form(at: &At, repo: Option<&str>, branch: Option<&str>) -> apps::AppForm {
    apps::AppForm {
        source: "git".into(),
        git_url: some(repo).unwrap_or(at.url).to_string(),
        git_branch: some(branch).unwrap_or(at.branch).to_string(),
        ..Default::default()
    }
}

fn database(at: &At, key: String, name: &str, kind: &str, version: Option<&str>) -> Item {
    let kind = databases::find(kind).unwrap_or_else(|| unreachable!("known kind {kind}"));
    // Only a plain major version picks the tag: anything else keeps the
    // tested default.
    let image = match version.filter(|v| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())) {
        Some(v) => format!("{}:{v}-alpine", kind.repository()),
        None => kind.image.to_string(),
    };
    Item {
        key,
        name: name.to_string(),
        project: at.project.clone(),
        environment: at.environment.clone(),
        slug: slugify(name, 29),
        what: format!("{} {image}", kind.label),
        domains: Vec::new(),
        vars: 0,
        notes: vec!["Starts empty with a new password: load the data with a dump import.".into()],
        make: Make::Database {
            kind: kind.kind,
            image,
        },
        project_name: at.project_name.clone(),
        app: String::new(),
        joins: None,
        imported: None,
    }
}

/// A command as a container runs it: through `sh -c` when it needs a
/// shell, as the platforms run it, else as is.
fn shell(command: &str) -> String {
    let command = command.trim();
    if !command.contains(['&', '|', ';', '<', '>', '`', '(', '\n']) {
        return command.to_string();
    }
    shlex::try_quote(command).map_or_else(|_| command.to_string(), |q| format!("sh -c {q}"))
}

/// A new random secret, as a platform's generator makes one.
fn secret() -> String {
    format!("{}{}", databases::new_password(), databases::new_password())
}

fn some(s: Option<&str>) -> Option<&str> {
    s.map(str::trim).filter(|s| !s.is_empty())
}

/// `acme/shop` of `https://github.com/acme/shop.git`: its last segment.
fn repo_name(url: &str) -> String {
    let path = url.trim_end_matches('/');
    let last = path.rsplit(['/', ':']).next().unwrap_or(path);
    last.strip_suffix(".git").unwrap_or(last).to_string()
}

/// A component name: a process type, lowercased.
fn component_name(name: &str) -> Option<String> {
    let n = name.to_ascii_lowercase();
    apps::valid_name(&n).then_some(n)
}

/// `domain` and `domains` of the form from a list of hosts.
fn set_domains(form: &mut apps::AppForm, hosts: &[String]) {
    let mut hosts = hosts.iter().map(|h| h.trim().to_ascii_lowercase());
    form.domain = hosts.next().unwrap_or_default();
    form.domains = hosts.collect::<Vec<_>>().join("\n");
}

/// A path inside the repository, without `./` or surrounding slashes.
fn clean(path: &str) -> String {
    path.split('/')
        .filter(|p| !p.is_empty() && *p != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// `path` relative to `dir`, both inside the repository; `None` when
/// `path` is outside `dir`.
fn under(dir: &str, path: &str) -> Option<String> {
    let (dir, path) = (clean(dir), clean(path));
    if dir.is_empty() {
        return Some(path);
    }
    path.strip_prefix(&format!("{dir}/")).map(str::to_string)
}

/// The build drawer's (base directory, Dockerfile), without the defaults.
fn build(dir: &str, dockerfile: &str) -> (String, String) {
    let dockerfile = if dockerfile == "Dockerfile" {
        ""
    } else {
        dockerfile
    };
    (clean(dir), dockerfile.to_string())
}

fn port_var(vars: &mut Vec<Var>, default: u16) -> String {
    match vars.iter().find(|v| v.key == "PORT") {
        Some(Var { value: Some(p), .. }) if p.parse::<u16>().is_ok_and(|p| p > 0) => p.clone(),
        Some(_) => default.to_string(),
        None => {
            vars.push(Var {
                key: "PORT".into(),
                value: Some(default.to_string()),
                runtime: true,
            });
            default.to_string()
        }
    }
}

// ---------------------------------------------------------------- Heroku

#[derive(Deserialize, Default)]
#[serde(default)]
struct AppJson {
    name: Option<String>,
    env: BTreeMap<String, HerokuEnv>,
    addons: Vec<Addon>,
    formation: BTreeMap<String, Formation>,
    scripts: BTreeMap<String, serde_json::Value>,
    buildpacks: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum HerokuEnv {
    Value(String),
    Spec {
        #[serde(default)]
        value: Option<String>,
        #[serde(default = "yes")]
        required: bool,
        #[serde(default)]
        generator: Option<String>,
    },
}

const fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Addon {
    Plan(String),
    Spec {
        plan: String,
        #[serde(default, rename = "as")]
        attach_as: Option<String>,
        #[serde(default)]
        options: BTreeMap<String, serde_json::Value>,
    },
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Formation {
    quantity: Option<u32>,
}

/// Heroku's default port is random; Roolify's Apps get this one.
const HEROKU_PORT: u16 = 8080;

/// `type: command` lines of a Procfile, in order.
fn procfile(text: &str) -> Vec<(String, String)> {
    text.lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter_map(|l| l.split_once(':'))
        .map(|(t, c)| (t.trim().to_string(), c.trim().to_string()))
        .filter(|(t, c)| !t.is_empty() && !c.is_empty())
        .collect()
}

fn heroku(
    at: &At,
    app_json: Option<&str>,
    procfile_text: Option<&str>,
    out: &mut Out,
) -> Result<(), String> {
    let spec: AppJson = match app_json {
        Some(t) => serde_json::from_str(t).map_err(|e| format!("app.json is not valid: {e}"))?,
        None => AppJson::default(),
    };
    let app = some(spec.name.as_deref()).map_or_else(|| at.project_name.clone(), str::to_string);
    let mut vars = Vec::new();
    for (key, v) in spec.env {
        let value = match v {
            HerokuEnv::Value(s) => Some(s),
            HerokuEnv::Spec {
                generator: Some(g), ..
            } if g == "secret" => Some(secret()),
            HerokuEnv::Spec { value: Some(s), .. } => Some(s),
            // Optional and empty: nothing to set.
            HerokuEnv::Spec {
                required: false, ..
            } => continue,
            HerokuEnv::Spec { .. } => None,
        };
        vars.push(Var {
            key,
            value,
            runtime: true,
        });
    }
    let port = port_var(&mut vars, HEROKU_PORT);

    let mut links = Vec::new();
    for (i, addon) in spec.addons.iter().enumerate() {
        let (plan, attach, options) = match addon {
            Addon::Plan(p) => (p.as_str(), None, None),
            Addon::Spec {
                plan,
                attach_as,
                options,
            } => (plan.as_str(), attach_as.as_deref(), Some(options)),
        };
        let service = plan.split(':').next().unwrap_or(plan).trim();
        let (kind, var) = match service {
            "heroku-postgresql" => ("postgres", "DATABASE"),
            "heroku-redis" => ("redis", "REDIS"),
            _ => {
                out.skip(
                    plan,
                    "A Heroku add-on Roolify does not run: set the variables it gave by hand.",
                );
                continue;
            }
        };
        let version = options
            .and_then(|o| o.get("version"))
            .and_then(serde_json::Value::as_str);
        let key = format!("heroku:addon:{i}");
        out.items.push(database(
            at,
            key.clone(),
            &format!("{app}-{kind}"),
            kind,
            version,
        ));
        // Heroku names the variable after the attachment: `as: CACHE` is
        // CACHE_URL.
        let var = some(attach).unwrap_or(var);
        links.push((format!("{}_URL", var.to_ascii_uppercase()), key));
    }

    let mut processes = procfile_text.map(procfile).unwrap_or_default();
    if processes.is_empty() {
        // Railpack finds how to start it, as Heroku's buildpacks did.
        processes.push(("web".into(), String::new()));
    }
    // The web process, else the first that is not the release phase,
    // becomes the App; the others join it.
    let main = processes
        .iter()
        .position(|(t, _)| t == "web")
        .or_else(|| processes.iter().position(|(t, _)| t != "release"));
    let Some(main) = main else {
        out.skip(
            "release",
            "A release command needs a process whose image it runs.",
        );
        return Ok(());
    };
    let (main_type, main_cmd) = processes.remove(main);
    let main_key = format!("heroku:{main_type}");
    let mut c = Component::new(main_key.clone(), &app, git_form(at, None, None));
    c.form.command = shell(&main_cmd);
    if main_type == "web" {
        c.form.port = port;
    } else {
        c.form.role = "worker".into();
    }
    let scaled: Vec<String> = spec
        .formation
        .iter()
        .filter(|(_, f)| f.quantity.unwrap_or(1) > 1)
        .map(|(t, f)| format!("{t} ×{}", f.quantity.unwrap_or(1)))
        .collect();
    if !scaled.is_empty() {
        c.notes.push(format!(
            "Heroku ran {}: Roolify runs one container each, more as Swarm replicas.",
            scaled.join(", ")
        ));
    }
    if !spec.buildpacks.is_empty() {
        c.notes.push(
            "Its buildpacks stay behind: Roolify builds with the Dockerfile, or Railpack without one."
                .into(),
        );
    }
    if let Some(script) = spec.scripts.get("postdeploy") {
        let cmd = script
            .as_str()
            .or_else(|| script.get("command").and_then(serde_json::Value::as_str))
            .unwrap_or_default();
        c.notes.push(format!(
            "The postdeploy script ({cmd}) ran once on Heroku: run it from the terminal after the first deploy."
        ));
    }
    let shared = |c: &mut Component| {
        c.vars = vars
            .iter()
            .map(|v| Var {
                key: v.key.clone(),
                value: v.value.clone(),
                runtime: true,
            })
            .collect();
        c.links.clone_from(&links);
    };
    shared(&mut c);
    c.push(at, out);
    for (kind, cmd) in processes {
        let Some(name) = component_name(&kind) else {
            out.skip(
                &kind,
                "Not a name Roolify takes for a component: use lowercase letters, digits, - or _.",
            );
            continue;
        };
        let role = if kind == "release" { "job" } else { "worker" };
        let mut c = Component::joining(
            format!("heroku:{kind}"),
            &name,
            (&main_key, &app),
            role,
            &cmd,
        );
        if role == "job" {
            c.notes.push(
                "Runs in every deploy before the new version serves, as Heroku's release phase."
                    .into(),
            );
        }
        shared(&mut c);
        c.push(at, out);
    }
    Ok(())
}

// ---------------------------------------------------------------- Render

#[derive(Deserialize, Default)]
#[serde(default)]
struct Blueprint {
    services: Vec<Service>,
    databases: Vec<RenderDb>,
    #[serde(rename = "envVarGroups")]
    groups: Vec<Group>,
    projects: Vec<RenderProject>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RenderProject {
    name: String,
    environments: Vec<RenderEnvironment>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RenderEnvironment {
    name: String,
    services: Vec<Service>,
    databases: Vec<RenderDb>,
    #[serde(rename = "envVarGroups")]
    groups: Vec<Group>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Service {
    #[serde(rename = "type")]
    kind: String,
    name: String,
    /// `env` is its deprecated name.
    #[serde(alias = "env")]
    runtime: String,
    repo: Option<String>,
    branch: Option<String>,
    root_dir: Option<String>,
    build_command: Option<String>,
    start_command: Option<String>,
    pre_deploy_command: Option<String>,
    dockerfile_path: Option<String>,
    docker_context: Option<String>,
    docker_command: Option<String>,
    image: Option<RenderImage>,
    health_check_path: Option<String>,
    schedule: Option<String>,
    domains: Vec<String>,
    num_instances: Option<u32>,
    scaling: Option<serde_yaml_ng::Value>,
    disk: Option<Disk>,
    env_vars: Vec<EnvVar>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct RenderImage {
    url: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Disk {
    mount_path: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RenderDb {
    name: String,
    postgres_major_version: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Group {
    name: String,
    env_vars: Vec<EnvVar>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
struct EnvVar {
    key: String,
    value: Option<serde_yaml_ng::Value>,
    generate_value: bool,
    sync: Option<bool>,
    from_database: Option<From>,
    from_service: Option<From>,
    from_group: Option<String>,
}

#[derive(Deserialize, Default, Clone)]
#[serde(default, rename_all = "camelCase")]
struct From {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    property: Option<String>,
    env_var_key: Option<String>,
}

/// Render's default `PORT`.
const RENDER_PORT: u16 = 10000;

fn render(at: &At, text: &str, out: &mut Out) -> Result<(), String> {
    let bp: Blueprint = serde_yaml_ng::from_str(text)
        .map_err(|e| format!("render.yaml is not a valid Blueprint: {e}"))?;
    render_place(at, bp.services, bp.databases, &bp.groups, out);
    for p in bp.projects {
        for e in p.environments {
            let here = At {
                url: at.url,
                branch: at.branch,
                project: slugify(&p.name, 32),
                project_name: p.name.clone(),
                environment: slugify(&e.name, 32),
            };
            render_place(&here, e.services, e.databases, &e.groups, out);
        }
    }
    Ok(())
}

fn render_key(name: &str) -> String {
    format!("render:service:{name}")
}

fn render_db_key(name: &str) -> String {
    format!("render:db:{name}")
}

fn render_place(
    at: &At,
    services: Vec<Service>,
    dbs: Vec<RenderDb>,
    groups: &[Group],
    out: &mut Out,
) {
    for d in &dbs {
        out.items.push(database(
            at,
            render_db_key(&d.name),
            &d.name,
            "postgres",
            d.postgres_major_version.as_deref(),
        ));
    }
    let stores: Vec<&str> = services
        .iter()
        .filter(|s| matches!(s.kind.as_str(), "keyvalue" | "redis"))
        .map(|s| s.name.as_str())
        .collect();
    for name in &stores {
        out.items
            .push(database(at, render_key(name), name, "redis", None));
    }
    let names = Names {
        dbs: dbs.iter().map(|d| d.name.as_str()).collect(),
        stores,
    };
    // Crons run the image of a service built from the same place.
    let mut crons = Vec::new();
    let mut built: Vec<(String, &Service)> = Vec::new();
    for s in &services {
        let role = match s.kind.as_str() {
            "web" => "public",
            "pserv" => "internal",
            "worker" => "worker",
            "cron" => {
                crons.push(s);
                continue;
            }
            "keyvalue" | "redis" => continue,
            other => {
                out.skip(
                    &s.name,
                    format!("A Render {other} service has no Roolify counterpart."),
                );
                continue;
            }
        };
        if s.runtime == "static" {
            out.skip(
                &s.name,
                "A static site: build it into a web server image, or serve it from an App.",
            );
            continue;
        }
        let key = render_key(&s.name);
        let mut c = render_component(at, s, key.clone(), groups, &names);
        c.form.role = if role == "public" {
            String::new()
        } else {
            role.into()
        };
        if role == "public" {
            c.form.health_path = some(s.health_check_path.as_deref())
                .unwrap_or_default()
                .into();
            set_domains(&mut c.form, &s.domains);
        }
        if role != "worker" {
            c.form.port = port_var(&mut c.vars, RENDER_PORT);
        }
        let pre = some(s.pre_deploy_command.as_deref()).map(str::to_string);
        let vars = c
            .vars
            .iter()
            .map(|v| Var {
                key: v.key.clone(),
                value: v.value.clone(),
                runtime: true,
            })
            .collect();
        let links = c.links.clone();
        c.push(at, out);
        if let Some(cmd) = pre {
            let mut j = Component::joining(
                format!("{key}:pre-deploy"),
                "pre-deploy",
                (&key, &s.name),
                "job",
                &cmd,
            );
            j.notes.push("Runs in every deploy before the new version serves, as Render's pre-deploy command.".into());
            j.vars = vars;
            j.links = links;
            j.push(at, out);
        }
        built.push((key, s));
    }
    for s in crons {
        let source = built.iter().find(|(_, b)| {
            b.repo == s.repo
                && b.branch == s.branch
                && b.root_dir == s.root_dir
                && b.runtime == s.runtime
                && b.dockerfile_path == s.dockerfile_path
                && b.image.as_ref().map(|i| &i.url) == s.image.as_ref().map(|i| &i.url)
        });
        let Some((parent, p)) = source else {
            out.skip(
                &s.name,
                "A Roolify job runs the image of another component, and no service here builds the same source.",
            );
            continue;
        };
        let Some(name) = component_name(&slugify(&s.name, 31)) else {
            out.skip(&s.name, "Not a name Roolify takes for a component.");
            continue;
        };
        let command = some(s.start_command.as_deref())
            .or(some(s.docker_command.as_deref()))
            .unwrap_or_default();
        let mut c = Component::joining(
            render_key(&s.name),
            &name,
            (parent, &p.name),
            "job",
            command,
        );
        let schedule = s.schedule.as_deref().unwrap_or_default().trim();
        c.form.schedule = schedule.to_string();
        c.what = format!("Job at {schedule} (UTC) running {}'s image", p.name);
        c.notes
            .push(format!("Also runs in every deploy of {}.", p.name));
        let rest = render_component(at, s, String::new(), groups, &names);
        c.vars = rest.vars;
        c.links = rest.links;
        c.notes.extend(rest.notes);
        c.push(at, out);
    }
}

/// The databases and Key Value stores of the same Blueprint, by name.
struct Names<'a> {
    dbs: Vec<&'a str>,
    stores: Vec<&'a str>,
}

fn render_component(
    at: &At,
    s: &Service,
    key: String,
    groups: &[Group],
    names: &Names,
) -> Component {
    let mut notes = Vec::new();
    let mut form;
    let mut built = (String::new(), String::new());
    if s.runtime == "image" {
        form = apps::AppForm {
            source: "image".into(),
            image: s
                .image
                .as_ref()
                .map(|i| i.url.trim().to_string())
                .unwrap_or_default(),
            ..Default::default()
        };
        form.command = shell(some(s.docker_command.as_deref()).unwrap_or_default());
    } else {
        form = git_form(at, s.repo.as_deref(), s.branch.as_deref());
        let root = s.root_dir.as_deref().unwrap_or_default();
        if s.runtime == "docker" {
            let context = format!("{root}/{}", s.docker_context.as_deref().unwrap_or("."));
            let file = format!(
                "{root}/{}",
                s.dockerfile_path.as_deref().unwrap_or("Dockerfile")
            );
            match under(&context, &file) {
                Some(f) => built = build(&context, &f),
                None => {
                    built = build(&context, "");
                    notes.push(format!(
                        "Its Dockerfile {} is outside the build context {}: move it, then set it under Build.",
                        clean(&file),
                        clean(&context)
                    ));
                }
            }
            form.command = shell(some(s.docker_command.as_deref()).unwrap_or_default());
        } else {
            built = build(root, "");
            form.command = shell(some(s.start_command.as_deref()).unwrap_or_default());
            if let Some(b) = some(s.build_command.as_deref()) {
                notes.push(format!(
                    "Its build command stays behind ({b}): Railpack finds one, or set RAILPACK_BUILD_CMD as a build arg."
                ));
            }
        }
    }
    let instances = s.num_instances.unwrap_or(1);
    if instances > 1 || s.scaling.is_some() {
        notes.push("Render ran more than one instance: Roolify runs one container, more as Swarm replicas.".into());
    }
    if let Some(d) = &s.disk {
        notes.push(format!(
            "Its disk at {} stays on Render: add a volume there and copy the data.",
            d.mount_path
        ));
    }
    let mut c = Component::new(key, &s.name, form);
    c.build = built;
    c.notes = notes;
    let mut vars = Vec::new();
    for v in &s.env_vars {
        match v.from_group.as_deref() {
            Some(g) => match groups.iter().find(|x| x.name == g) {
                Some(group) => vars.extend(group.env_vars.iter().cloned()),
                None => c.notes.push(format!(
                    "Group {g} is not in render.yaml: set its variables by hand."
                )),
            },
            None => vars.push(v.clone()),
        }
    }
    for v in vars {
        render_var(v, names, &mut c);
    }
    c
}

fn render_var(v: EnvVar, names: &Names, c: &mut Component) {
    let value = |val: Option<String>| Var {
        key: v.key.clone(),
        value: val,
        runtime: true,
    };
    if let Some(f) = &v.from_database {
        let property = f.property.as_deref().unwrap_or_default();
        if property == "connectionString" && names.dbs.contains(&f.name.as_str()) {
            c.links.push((v.key.clone(), render_db_key(&f.name)));
        } else {
            c.notes.push(format!(
                "{} read {property} of database {}: copy it from that database's Overview.",
                v.key, f.name
            ));
        }
    } else if let Some(f) = &v.from_service {
        let property = f.property.as_deref().unwrap_or_default();
        if property == "connectionString" && names.stores.contains(&f.name.as_str()) {
            c.links.push((v.key.clone(), render_key(&f.name)));
        } else {
            let what = f.env_var_key.as_deref().unwrap_or(property);
            c.notes.push(format!(
                "{} read {what} of service {}: set it after; a component reaches another by its name.",
                v.key, f.name
            ));
        }
    } else if v.generate_value {
        c.vars.push(value(Some(secret())));
    } else if let Some(val) = &v.value {
        let text = match val {
            serde_yaml_ng::Value::String(s) => s.clone(),
            serde_yaml_ng::Value::Number(n) => n.to_string(),
            serde_yaml_ng::Value::Bool(b) => b.to_string(),
            _ => String::new(),
        };
        c.vars.push(value(Some(text)));
    } else {
        // `sync: false`, or no value at all: the Admin sets it.
        c.vars.push(value(None));
    }
}

// ----------------------------------------------------------------- Fly.io

#[derive(Deserialize, Default)]
#[serde(default)]
struct FlyToml {
    app: Option<String>,
    build: FlyBuild,
    deploy: FlyDeploy,
    env: BTreeMap<String, toml::Value>,
    processes: BTreeMap<String, String>,
    http_service: Option<HttpService>,
    services: Vec<FlyService>,
    checks: BTreeMap<String, FlyCheck>,
    #[serde(deserialize_with = "one_or_many")]
    mounts: Vec<Mount>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FlyBuild {
    image: Option<String>,
    dockerfile: Option<String>,
    builder: Option<String>,
    args: BTreeMap<String, toml::Value>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FlyDeploy {
    release_command: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct HttpService {
    internal_port: Option<u16>,
    processes: Vec<String>,
    checks: Vec<FlyCheck>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FlyService {
    internal_port: Option<u16>,
    processes: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct FlyCheck {
    #[serde(rename = "type")]
    kind: Option<String>,
    path: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Mount {
    source: String,
    destination: String,
}

/// `[mounts]` is a table or an array of tables.
fn one_or_many<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<Mount>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum M {
        One(Mount),
        Many(Vec<Mount>),
    }
    Ok(match M::deserialize(d)? {
        M::One(m) => vec![m],
        M::Many(m) => m,
    })
}

/// Fly's default `internal_port`.
const FLY_PORT: u16 = 8080;

fn toml_text(v: &toml::Value) -> String {
    match v {
        toml::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn fly(at: &At, text: &str, out: &mut Out) -> Result<(), String> {
    let f: FlyToml =
        toml::from_str(text).map_err(|e| format!("fly.toml is not valid TOML: {}", e.message()))?;
    let app = some(f.app.as_deref()).map_or_else(|| at.project_name.clone(), str::to_string);
    let vars: Vec<(String, String)> = f
        .env
        .iter()
        .map(|(k, v)| (k.clone(), toml_text(v)))
        .collect();
    let mut form = match some(f.build.image.as_deref()) {
        Some(image) => apps::AppForm {
            source: "image".into(),
            image: image.into(),
            ..Default::default()
        },
        None => git_form(at, None, None),
    };
    let mut notes = Vec::new();
    let dockerfile = some(f.build.dockerfile.as_deref()).unwrap_or_default();
    if f.build.builder.is_some() {
        notes.push("Its Cloud Native Buildpacks builder stays behind: Roolify builds with the Dockerfile, or Railpack.".into());
    }
    if !f.build.args.is_empty() {
        notes.push(format!(
            "Its build args ({}) stay behind: add them under Build.",
            f.build.args.keys().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    for m in &f.mounts {
        notes.push(format!(
            "Volume {} at {} stays on Fly: add a volume there and copy the data.",
            m.source, m.destination
        ));
    }
    // The process group the HTTP service serves: Fly's default is `app`.
    let http = f.http_service.as_ref();
    let service = f.services.first();
    let served = http
        .map(|h| h.processes.clone())
        .or_else(|| service.map(|s| s.processes.clone()))
        .and_then(|p| p.into_iter().next())
        .unwrap_or_else(|| "app".into());
    let port = http
        .and_then(|h| h.internal_port)
        .or_else(|| service.and_then(|s| s.internal_port));
    let health = http
        .and_then(|h| h.checks.iter().find_map(|c| some(c.path.as_deref())))
        .or_else(|| {
            f.checks
                .values()
                .filter(|c| c.kind.as_deref() == Some("http"))
                .find_map(|c| some(c.path.as_deref()))
        })
        .unwrap_or_default();
    let mut processes: Vec<(String, String)> = f.processes.into_iter().collect();
    let main = processes
        .iter()
        .position(|(n, _)| *n == served)
        .map(|i| processes.remove(i));
    let has_service = http.is_some() || service.is_some();
    form.command = main.map(|(_, c)| c).unwrap_or_default();
    if has_service {
        form.port = port.unwrap_or(FLY_PORT).to_string();
        form.health_path = health.to_string();
    } else {
        form.role = "worker".into();
    }
    let key = format!("fly:{app}");
    let mut c = Component::new(key.clone(), &app, form);
    c.build = build("", dockerfile);
    c.notes = notes;
    let as_vars = |c: &mut Component| {
        c.vars = vars
            .iter()
            .map(|(k, v)| Var {
                key: k.clone(),
                value: Some(v.clone()),
                runtime: true,
            })
            .collect();
    };
    as_vars(&mut c);
    c.push(at, out);
    for (group, cmd) in processes {
        let Some(name) = component_name(&group) else {
            out.skip(&group, "Not a name Roolify takes for a component.");
            continue;
        };
        // Fly runs process commands without a shell.
        let mut w = Component::joining(
            format!("fly:{app}:{group}"),
            &name,
            (&key, &app),
            "worker",
            &cmd,
        );
        w.form.command = cmd;
        as_vars(&mut w);
        w.push(at, out);
    }
    if let Some(cmd) = some(f.deploy.release_command.as_deref()) {
        let mut j = Component::joining(
            format!("fly:{app}:release"),
            "release",
            (&key, &app),
            "job",
            cmd,
        );
        j.form.command = cmd.to_string();
        j.notes.push(
            "Runs in every deploy before the new version serves, as Fly's release command.".into(),
        );
        as_vars(&mut j);
        j.push(at, out);
    }
    Ok(())
}

// ---------------------------------------------------------------- Railway

#[derive(Deserialize, Default)]
#[serde(default)]
struct RailwayConfig {
    build: RailwayBuild,
    deploy: RailwayDeploy,
    environments: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RailwayBuild {
    builder: Option<String>,
    build_command: Option<String>,
    dockerfile_path: Option<String>,
    watch_patterns: Vec<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RailwayDeploy {
    start_command: Option<String>,
    pre_deploy_command: Option<StringOrList>,
    healthcheck_path: Option<String>,
    cron_schedule: Option<String>,
    num_replicas: Option<u32>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum StringOrList {
    One(String),
    Many(Vec<String>),
}

/// Railway's `PORT` is random; Roolify's Apps get this one.
const RAILWAY_PORT: u16 = 8080;

fn railway(at: &At, r: RailwayConfig, out: &mut Out) {
    let name = at.project_name.clone();
    if let Some(cron) = some(r.deploy.cron_schedule.as_deref()) {
        out.skip(
            &name,
            format!("A cron service ({cron}): a Roolify job runs the image of another component, so add it as a job of the App it belongs to."),
        );
        return;
    }
    let mut form = git_form(at, None, None);
    form.command = shell(some(r.deploy.start_command.as_deref()).unwrap_or_default());
    form.health_path = some(r.deploy.healthcheck_path.as_deref())
        .unwrap_or_default()
        .into();
    form.watch_paths = r.build.watch_patterns.join("\n");
    let mut c = Component::new(format!("railway:{name}"), &name, form);
    let builder = r.build.builder.as_deref().unwrap_or("RAILPACK");
    if builder == "DOCKERFILE" {
        c.build = build(
            "",
            some(r.build.dockerfile_path.as_deref()).unwrap_or_default(),
        );
    } else if builder != "RAILPACK" {
        c.notes.push(format!(
            "Railway built it with {builder}: Roolify uses Railpack."
        ));
    }
    if let Some(b) = some(r.build.build_command.as_deref()) {
        c.notes.push(format!(
            "Its build command stays behind ({b}): Railpack finds one, or set RAILPACK_BUILD_CMD as a build arg."
        ));
    }
    if r.deploy.num_replicas.unwrap_or(1) > 1 {
        c.notes.push("Railway ran more than one replica: Roolify runs one container, more as Swarm replicas.".into());
    }
    if !r.environments.is_empty() {
        c.notes.push(format!(
            "Its overrides for {} stay behind.",
            r.environments
                .keys()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    c.form.port = port_var(&mut c.vars, RAILWAY_PORT);
    c.notes
        .push("Railway's variables are not in the repository: set them before deploying.".into());
    let parent = c.key.clone();
    c.push(at, out);
    let pre = match r.deploy.pre_deploy_command {
        Some(StringOrList::One(s)) => s,
        Some(StringOrList::Many(l)) => l.join(" && "),
        None => String::new(),
    };
    if !pre.trim().is_empty() {
        let mut j = Component::joining(
            format!("{parent}:pre-deploy"),
            "pre-deploy",
            (&parent, &name),
            "job",
            &pre,
        );
        j.notes.push(
            "Runs in every deploy before the new version serves, as Railway's pre-deploy command."
                .into(),
        );
        j.push(at, out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const URL: &str = "https://github.com/acme/shop.git";

    fn files(list: &[(&str, &str)]) -> Files {
        list.iter()
            .map(|(n, t)| ((*n).to_string(), (*t).to_string()))
            .collect()
    }

    fn planned(list: &[(&str, &str)]) -> Plan {
        plan(URL, "main", &files(list)).expect("plans")
    }

    fn item<'a>(p: &'a Plan, key: &str) -> &'a Item {
        p.items
            .iter()
            .find(|i| i.key == key)
            .unwrap_or_else(|| panic!("no item {key}"))
    }

    type Pairs = Vec<(String, String)>;

    /// An App item's form, build, variables and links.
    fn app(i: &Item) -> (&apps::AppForm, &(String, String), &Pairs, &Pairs) {
        match &i.make {
            Make::App {
                form,
                build,
                env,
                links,
            } => (form, build, env, links),
            _ => panic!("{} is not an App", i.key),
        }
    }

    fn var<'a>(env: &'a [(String, String)], k: &str) -> Option<&'a str> {
        env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
    }

    fn db(i: &Item) -> (&str, &str) {
        match &i.make {
            Make::Database { kind, image } => (kind, image),
            _ => panic!("{} is not a database", i.key),
        }
    }

    fn keys(p: &Plan) -> Vec<&str> {
        p.items.iter().map(|i| i.key.as_str()).collect()
    }

    fn skipped(p: &Plan) -> Vec<&str> {
        p.skipped.iter().map(|s| s.name.as_str()).collect()
    }

    const APP_JSON: &str = include_str!("../../tests/fixtures/import/heroku/app.json");
    const PROCFILE: &str = include_str!("../../tests/fixtures/import/heroku/Procfile");
    const RENDER: &str = include_str!("../../tests/fixtures/import/render/render.yaml");
    const FLY: &str = include_str!("../../tests/fixtures/import/fly/fly.toml");
    const RAILWAY_TOML: &str = include_str!("../../tests/fixtures/import/railway/railway.toml");
    const RAILWAY_JSON: &str = include_str!("../../tests/fixtures/import/railway/railway.json");

    #[test]
    fn heroku_processes_become_one_app_with_its_workers_and_release_job() {
        let p = planned(&[("app.json", APP_JSON), ("Procfile", PROCFILE)]);
        assert_eq!(p.source, Source::Repo);
        assert_eq!(p.host, URL);
        assert_eq!(
            keys(&p),
            [
                "heroku:addon:1",
                "heroku:addon:2",
                "heroku:web",
                "heroku:release",
                "heroku:worker",
                "heroku:urgentworker"
            ]
        );
        let web = item(&p, "heroku:web");
        assert_eq!(
            (web.slug.as_str(), web.project.as_str()),
            ("small-sharp-tool", "shop")
        );
        assert_eq!(web.environment, "production");
        let (form, build, env, links) = app(web);
        assert_eq!(
            (
                form.source.as_str(),
                form.git_url.as_str(),
                form.git_branch.as_str()
            ),
            ("git", URL, "main")
        );
        assert_eq!(form.command, "bundle exec rails server -p $PORT");
        assert_eq!((form.role.as_str(), form.port.as_str()), ("", "8080"));
        assert_eq!(build, &(String::new(), String::new()));
        assert_eq!(var(env, "RAILS_ENV"), Some("production"));
        assert_eq!(var(env, "WEB_CONCURRENCY"), Some("5"));
        assert_eq!(var(env, "PORT"), Some("8080"));
        let secret = var(env, "SECRET_TOKEN").expect("generated");
        assert_eq!(secret.len(), 64);
        assert!(var(env, "STRIPE_API_KEY").is_none() && var(env, "SENTRY_DSN").is_none());
        assert_eq!(
            links,
            &[
                ("CACHE_URL".to_string(), "heroku:addon:1".to_string()),
                ("DATABASE_URL".to_string(), "heroku:addon:2".to_string())
            ]
        );
        assert_eq!(web.vars, env.len() + 2);
        let notes = web.notes.join("\n");
        for part in [
            "Set STRIPE_API_KEY before deploying.",
            "web ×2",
            "buildpacks",
            "bundle exec rake bootstrap",
        ] {
            assert!(notes.contains(part), "{part} in {notes}");
        }

        let release = item(&p, "heroku:release");
        assert_eq!(release.joins.as_deref(), Some("heroku:web"));
        assert_eq!(
            release.what,
            "Job running Small Sharp Tool's image: ./release-tasks.sh"
        );
        let (form, _, env, links) = app(release);
        assert_eq!((form.role.as_str(), form.name.as_str()), ("job", "release"));
        assert_eq!(form.command, "./release-tasks.sh");
        assert_eq!(
            var(env, "SECRET_TOKEN"),
            Some(secret),
            "one secret for the whole App"
        );
        assert_eq!(links.len(), 2);

        let (form, ..) = app(item(&p, "heroku:worker"));
        assert_eq!(
            (form.role.as_str(), form.command.as_str()),
            ("worker", "env QUEUE=* bundle exec rake resque:work")
        );
        let (form, ..) = app(item(&p, "heroku:urgentworker"));
        assert_eq!(
            form.command,
            "sh -c 'env QUEUE=urgent bundle exec rake resque:work && echo done'"
        );

        assert_eq!(db(item(&p, "heroku:addon:1")), ("redis", "redis:7-alpine"));
        assert_eq!(
            db(item(&p, "heroku:addon:2")),
            ("postgres", "postgres:16-alpine")
        );
        assert_eq!(item(&p, "heroku:addon:2").slug, "small-sharp-tool-postgres");
        assert_eq!(skipped(&p), ["openredis"]);
    }

    #[test]
    fn a_procfile_alone_names_the_app_after_the_repository() {
        let p = planned(&[("Procfile", "# processes\nworker: ./run\n")]);
        assert_eq!(keys(&p), ["heroku:worker"]);
        let (form, _, env, _) = app(&p.items[0]);
        assert_eq!(
            (
                p.items[0].name.as_str(),
                form.role.as_str(),
                form.command.as_str()
            ),
            ("shop", "worker", "./run")
        );
        assert_eq!(var(env, "PORT"), Some("8080"));
    }

    #[test]
    fn render_services_map_to_apps_jobs_and_linked_databases() {
        let p = planned(&[("render.yaml", RENDER)]);
        assert_eq!(
            keys(&p),
            [
                "render:db:django-db",
                "render:service:cache",
                "render:service:django-app",
                "render:service:django-app:pre-deploy",
                "render:service:queue",
                "render:service:internal-api",
                "render:service:nightly"
            ]
        );
        assert_eq!(
            db(item(&p, "render:db:django-db")),
            ("postgres", "postgres:16-alpine")
        );
        assert_eq!(
            db(item(&p, "render:service:cache")),
            ("redis", "redis:7-alpine")
        );

        let web = item(&p, "render:service:django-app");
        assert_eq!(web.domains, ["example.com", "www.example.com"]);
        let (form, build, env, links) = app(web);
        assert_eq!(form.command, "gunicorn mysite.wsgi:application");
        assert_eq!(
            (form.port.as_str(), form.health_path.as_str()),
            ("10000", "/healthz")
        );
        assert_eq!(
            (form.domain.as_str(), form.domains.as_str()),
            ("example.com", "www.example.com")
        );
        assert_eq!(build, &("web".to_string(), String::new()));
        assert_eq!(
            links,
            &[
                (
                    "DATABASE_URL".to_string(),
                    "render:db:django-db".to_string()
                ),
                ("REDIS_URL".to_string(), "render:service:cache".to_string())
            ]
        );
        assert_eq!(var(env, "DJANGO_SETTINGS_MODULE"), Some("mysite.settings"));
        assert_eq!(var(env, "WEB_CONCURRENCY"), Some("4"));
        assert_eq!(var(env, "LOG_LEVEL"), Some("info"), "from its group");
        assert_eq!(var(env, "PORT"), Some("10000"));
        assert_eq!(var(env, "SECRET_KEY").map(str::len), Some(64));
        assert!(var(env, "STRIPE_API_KEY").is_none());
        let notes = web.notes.join("\n");
        for part in [
            "Set STRIPE_API_KEY before deploying.",
            "DB_USER read user of database django-db",
            "API_HOST read hostport of service internal-api",
            "pip install -r requirements.txt",
            "more than one instance",
        ] {
            assert!(notes.contains(part), "{part} in {notes}");
        }

        let pre = item(&p, "render:service:django-app:pre-deploy");
        assert_eq!(pre.joins.as_deref(), Some("render:service:django-app"));
        let (form, _, env, links) = app(pre);
        assert_eq!(
            (form.role.as_str(), form.command.as_str()),
            ("job", "python manage.py migrate")
        );
        assert!(var(env, "SECRET_KEY").is_some() && links.len() == 2);

        let queue = item(&p, "render:service:queue");
        let (form, build, ..) = app(queue);
        assert_eq!((form.role.as_str(), form.port.as_str()), ("worker", ""));
        assert_eq!(form.command, "./bin/worker --queue default");
        assert_eq!(
            build,
            &("worker".to_string(), "Dockerfile.worker".to_string())
        );
        assert!(queue.notes.iter().any(|n| n.contains("/var/data")));

        let (form, ..) = app(item(&p, "render:service:internal-api"));
        assert_eq!(
            (form.source.as_str(), form.image.as_str()),
            ("image", "docker.io/library/nginx:1.27")
        );
        assert_eq!(
            (form.role.as_str(), form.port.as_str()),
            ("internal", "10000")
        );

        let cron = item(&p, "render:service:nightly");
        assert_eq!(cron.joins.as_deref(), Some("render:service:django-app"));
        let (form, ..) = app(cron);
        assert_eq!(
            (form.role.as_str(), form.schedule.as_str()),
            ("job", "0 3 * * *")
        );
        assert_eq!(form.command, "python manage.py clearsessions");

        assert_eq!(skipped(&p), ["docs", "report"]);
    }

    #[test]
    fn render_projects_place_their_services_in_their_environments() {
        let yaml = "projects:\n  - name: Shop Front\n    environments:\n      - name: Staging\n        services:\n          - type: worker\n            name: jobs\n            runtime: node\n            startCommand: node jobs.js\n";
        let p = planned(&[("render.yaml", yaml)]);
        let i = item(&p, "render:service:jobs");
        assert_eq!(
            (
                i.project.as_str(),
                i.project_name.as_str(),
                i.environment.as_str()
            ),
            ("shop-front", "Shop Front", "staging")
        );
    }

    #[test]
    fn fly_app_takes_its_port_check_processes_and_release_command() {
        let p = planned(&[("fly.toml", FLY)]);
        assert_eq!(
            keys(&p),
            [
                "fly:fly-shop",
                "fly:fly-shop:worker",
                "fly:fly-shop:release"
            ]
        );
        let main = item(&p, "fly:fly-shop");
        let (form, build, env, _) = app(main);
        assert_eq!(
            (form.port.as_str(), form.health_path.as_str()),
            ("3000", "/health")
        );
        assert_eq!(form.command, "node server.js");
        assert_eq!(build, &(String::new(), "Dockerfile.prod".to_string()));
        assert_eq!(var(env, "NODE_ENV"), Some("production"));
        assert_eq!(var(env, "WORKERS"), Some("4"));
        let notes = main.notes.join("\n");
        assert!(
            notes.contains("NODE_VERSION") && notes.contains("Volume data at /data"),
            "{notes}"
        );

        let w = item(&p, "fly:fly-shop:worker");
        assert_eq!(w.joins.as_deref(), Some("fly:fly-shop"));
        let (form, _, env, _) = app(w);
        assert_eq!(
            (form.role.as_str(), form.command.as_str()),
            ("worker", "node worker.js")
        );
        assert_eq!(var(env, "NODE_ENV"), Some("production"));
        let (form, ..) = app(item(&p, "fly:fly-shop:release"));
        assert_eq!(
            (form.role.as_str(), form.command.as_str()),
            ("job", "npx prisma migrate deploy")
        );
    }

    #[test]
    fn fly_image_without_a_service_is_a_worker() {
        let p = planned(&[("fly.toml", "app = \"cron-box\"\n[build]\nimage = \"ghcr.io/acme/box:1\"\n[mounts]\nsource = \"x\"\ndestination = \"/x\"\n")]);
        let i = item(&p, "fly:cron-box");
        let (form, ..) = app(i);
        assert_eq!(
            (
                form.source.as_str(),
                form.image.as_str(),
                form.role.as_str()
            ),
            ("image", "ghcr.io/acme/box:1", "worker")
        );
        assert!(i.notes.iter().any(|n| n.contains("Volume x at /x")));
    }

    #[test]
    fn railway_toml_maps_its_build_and_deploy() {
        let p = planned(&[("railway.toml", RAILWAY_TOML)]);
        assert_eq!(keys(&p), ["railway:shop", "railway:shop:pre-deploy"]);
        let i = item(&p, "railway:shop");
        let (form, build, env, _) = app(i);
        assert_eq!(
            build,
            &(String::new(), "docker/Dockerfile.railway".to_string())
        );
        assert_eq!(form.command, "npm run start");
        assert_eq!(
            (form.health_path.as_str(), form.port.as_str()),
            ("/ready", "8080")
        );
        assert_eq!(form.watch_paths, "src/**\npackage.json");
        assert_eq!(var(env, "PORT"), Some("8080"));
        assert!(i.notes.iter().any(|n| n.contains("more than one replica")));
        let pre = item(&p, "railway:shop:pre-deploy");
        assert_eq!(pre.joins.as_deref(), Some("railway:shop"));
        assert_eq!(app(pre).0.command, "npm run migrate");
    }

    #[test]
    fn a_railway_cron_service_is_skipped_and_json_wins_over_toml() {
        let p = planned(&[
            ("railway.json", RAILWAY_JSON),
            ("railway.toml", RAILWAY_TOML),
        ]);
        assert!(p.items.is_empty());
        assert_eq!(skipped(&p), ["shop"]);
        assert!(p.skipped[0].reason.contains("0 * * * *"));
    }

    #[test]
    fn every_platform_in_one_repository_is_offered() {
        let p = planned(&[("Procfile", "web: ./web\n"), ("fly.toml", "app = \"x\"\n")]);
        assert_eq!(keys(&p), ["heroku:web", "fly:x"]);
    }

    #[test]
    fn a_repository_without_platform_files_or_with_a_broken_one_is_refused() {
        let err = plan(URL, "main", &Files::new()).err().unwrap();
        assert!(err.contains("main has none of app.json"), "{err}");
        let err = plan(URL, "main", &files(&[("render.yaml", "services: [")]))
            .err()
            .unwrap();
        assert!(
            err.starts_with("render.yaml is not a valid Blueprint"),
            "{err}"
        );
        let err = plan(URL, "main", &files(&[("fly.toml", "app = ")]))
            .err()
            .unwrap();
        assert!(err.starts_with("fly.toml is not valid TOML"), "{err}");
    }

    #[test]
    fn helpers() {
        assert_eq!(repo_name("git@github.com:acme/shop.git"), "shop");
        assert_eq!(repo_name("https://gitlab.com/acme/shop/"), "shop");
        assert_eq!(shell("./run --x"), "./run --x");
        assert_eq!(shell("a && b"), "sh -c 'a && b'");
        assert_eq!(
            under("./worker", "worker/Dockerfile"),
            Some("Dockerfile".into())
        );
        assert_eq!(under("worker", "docker/Dockerfile"), None);
        assert_eq!(under(".", "./Dockerfile.x"), Some("Dockerfile.x".into()));
    }

    #[tokio::test]
    async fn only_plain_files_at_the_root_are_read() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("Procfile"), "web: ./web\n").unwrap();
        std::fs::write(dir.path().join("other.txt"), "x").unwrap();
        let got = read_files(dir.path()).await.unwrap();
        assert_eq!(got.keys().collect::<Vec<_>>(), ["Procfile"]);

        std::os::unix::fs::symlink("/etc/hosts", dir.path().join("fly.toml")).unwrap();
        assert_eq!(
            read_files(dir.path()).await.err().unwrap(),
            "fly.toml is not a plain file."
        );
    }
}
