//! Import from Coolify: read its API v4 once, with a token the Admin
//! pastes and nobody stores, and turn its applications and databases into
//! what Roolify would make of them. The plan waits in memory, bound to
//! that Admin, until they pick what to make. Data is not copied.

use std::{
    collections::{HashMap, HashSet},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

use reqwest::Url;
use sea_orm::DatabaseConnection;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

use crate::models::{apps, databases, groups};

/// Largest answer read from Coolify, per request.
const MAX_BODY: usize = 16 << 20;
/// How long a preview waits for the Admin to pick.
const PLAN_TTL: Duration = Duration::from_secs(30 * 60);

#[derive(Deserialize)]
struct Project {
    uuid: String,
    name: String,
}

#[derive(Deserialize)]
struct Environment {
    id: i64,
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Application {
    uuid: String,
    name: String,
    build_pack: String,
    git_repository: Option<String>,
    git_branch: Option<String>,
    docker_registry_image_name: Option<String>,
    docker_registry_image_tag: Option<String>,
    fqdn: Option<String>,
    ports_exposes: Option<String>,
    environment_id: Option<i64>,
    health_check_enabled: bool,
    health_check_path: Option<String>,
    base_directory: Option<String>,
    dockerfile_location: Option<String>,
    install_command: Option<String>,
    build_command: Option<String>,
    start_command: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Database {
    uuid: String,
    name: String,
    database_type: String,
    image: String,
    environment_id: Option<i64>,
    is_public: bool,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EnvVar {
    key: String,
    value: Option<String>,
    real_value: Option<String>,
    is_preview: bool,
    is_runtime: Option<bool>,
}

/// One thing the Admin may pick. Only `make` holds variable values, and
/// it is never serialized: the page shows names and counts.
#[derive(Clone, Serialize)]
pub struct Item {
    /// Coolify's uuid: what the form posts back.
    pub key: String,
    /// Coolify's name.
    pub name: String,
    /// Where it lands: project and environment slugs, and its own slug.
    pub project: String,
    pub environment: String,
    pub slug: String,
    /// "Image ...", "Git ...", "PostgreSQL ...".
    pub what: String,
    pub domains: Vec<String>,
    pub vars: usize,
    pub notes: Vec<String>,
    #[serde(skip)]
    pub make: Make,
    /// Coolify's project name, for the new project's title.
    #[serde(skip)]
    pub project_name: String,
}

#[derive(Clone)]
pub enum Make {
    App {
        form: Box<apps::AppForm>,
        /// Base directory and Dockerfile, as the Build drawer takes them.
        build: (String, String),
        env: Vec<(String, String)>,
    },
    Database {
        kind: &'static str,
        image: String,
    },
}

/// What stays in Coolify, and why.
#[derive(Clone, Serialize)]
pub struct Skipped {
    pub name: String,
    pub reason: String,
}

#[derive(Clone)]
pub struct Plan {
    pub items: Vec<Item>,
    pub skipped: Vec<Skipped>,
    /// The Coolify host, for the page title.
    pub host: String,
}

/// The base URL as typed, with or without Coolify's `/api/v1`.
///
/// # Errors
/// Not an http(s) URL, or one with a login, query or fragment.
pub fn base_url(typed: &str) -> Result<Url, String> {
    let bad = || "Enter Coolify's address, starting with http:// or https://.".to_string();
    let mut u = Url::parse(typed.trim()).map_err(|_| bad())?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return Err(bad());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("Leave the login out of the address; paste the API token below.".into());
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err("Enter the address without ? or #.".into());
    }
    let path = u.path().trim_end_matches('/');
    let path = path.strip_suffix("/api/v1").unwrap_or(path).to_string();
    u.set_path(&format!("{path}/api/v1/"));
    Ok(u)
}

struct Coolify {
    http: reqwest::Client,
    base: Url,
    token: String,
}

impl Coolify {
    /// One GET under `/api/v1`. Errors say what failed in words, without
    /// the token or the body.
    async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        let url = self
            .base
            .join(path)
            .map_err(|_| format!("bad path {path}"))?;
        let mut res = self
            .http
            .get(url)
            .bearer_auth(&self.token)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "Coolify did not answer in time.".to_string()
                } else {
                    format!(
                        "Could not reach {}: {}.",
                        self.base.host_str().unwrap_or_default(),
                        std::error::Error::source(&e)
                            .map_or_else(|| e.to_string(), ToString::to_string)
                    )
                }
            })?;
        let status = res.status();
        if status == reqwest::StatusCode::UNAUTHORIZED {
            return Err("Coolify refused the token. Create one in Coolify under Keys & Tokens > API tokens.".into());
        }
        if status.is_redirection() {
            return Err(format!(
                "Coolify answered {status} to /api/v1/{path}: enter the address the browser ends up on."
            ));
        }
        if !status.is_success() {
            return Err(format!(
                "Coolify answered {status} to /api/v1/{path}. Check that its API is on (Settings > Advanced) and the token belongs to the right team."
            ));
        }
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|e| e.without_url().to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY {
                return Err(format!("Coolify's answer to /api/v1/{path} is too large."));
            }
        }
        serde_json::from_slice(&body).map_err(|_| {
            format!("Coolify's answer to /api/v1/{path} is not what its API v4 returns.")
        })
    }
}

/// Everything read from Coolify.
pub struct Inventory {
    projects: Vec<(Project, Vec<Environment>)>,
    applications: Vec<(Application, Vec<EnvVar>)>,
    databases: Vec<Database>,
    host: String,
}

/// Read Coolify's projects, environments, applications (with their
/// variables) and databases with `token`, used for these requests only.
///
/// # Errors
/// What went wrong, in words for the form.
pub async fn read(base: Url, token: &str) -> Result<Inventory, String> {
    let token = token.trim();
    if token.is_empty() {
        return Err("Paste an API token from Coolify.".into());
    }
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("roolify/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("HTTPS client: {}", e.without_url()))?;
    let host = base.host_str().unwrap_or_default().to_string();
    let c = Coolify {
        http,
        base,
        token: token.to_string(),
    };
    let mut projects = Vec::new();
    for p in c.get::<Vec<Project>>("projects").await? {
        let envs = c
            .get(&format!("projects/{}/environments", segment(&p.uuid)?))
            .await?;
        projects.push((p, envs));
    }
    let mut applications = Vec::new();
    for a in c.get::<Vec<Application>>("applications").await? {
        // Only for what comes over: a skipped one's variables stay.
        let envs = match a.source() {
            Ok(_) => {
                c.get(&format!("applications/{}/envs", segment(&a.uuid)?))
                    .await?
            }
            Err(_) => Vec::new(),
        };
        applications.push((a, envs));
    }
    let databases = c.get("databases").await?;
    Ok(Inventory {
        projects,
        applications,
        databases,
        host,
    })
}

/// A uuid from Coolify as one path segment: anything but letters,
/// digits, `-` and `_` is percent-encoded. URLs read `%2E%2E` as `..`,
/// so an id of dots alone is refused.
fn segment(uuid: &str) -> Result<String, String> {
    if uuid.chars().all(|c| c == '.') {
        return Err("Coolify answered with an id that is not a uuid.".into());
    }
    Ok(uuid
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_') {
                char::from(b).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect())
}

/// A Roolify name from a Coolify one: lowercase letters, digits and
/// dashes, starting with a letter, at most `max` long.
fn slugify(name: &str, max: usize) -> String {
    let mut s = String::new();
    for c in name.to_ascii_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            s.push(c);
        } else if !s.is_empty() && !s.ends_with('-') {
            s.push('-');
        }
    }
    if !s.starts_with(|c: char| c.is_ascii_lowercase()) {
        s.insert_str(0, "app-");
    }
    s.truncate(max);
    let s = s.trim_end_matches('-').to_string();
    if s.len() < 2 {
        "app".into()
    } else {
        s
    }
}

/// Coolify's comma-separated URLs as Roolify routes: `host` or
/// `host/path`. Its generated sslip.io and nip.io names point at the old
/// server and are dropped; Roolify gives every App its own.
fn routes(fqdn: &str) -> (Vec<String>, bool) {
    let mut out = Vec::new();
    let mut dropped = false;
    for raw in fqdn.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some(u) = Url::parse(raw).ok().filter(|u| u.host_str().is_some()) else {
            continue;
        };
        let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
        if host.ends_with(".sslip.io") || host.ends_with(".nip.io") {
            dropped = true;
            continue;
        }
        let path = u.path().trim_end_matches('/');
        let route = if path.is_empty() {
            host
        } else {
            format!("{host}{path}")
        };
        if !out.contains(&route) {
            out.push(route);
        }
    }
    (out, dropped)
}

/// A Git URL Roolify clones: Coolify keeps `owner/repo` for GitHub
/// sources, which becomes its public HTTPS URL.
fn git_url(repo: &str) -> String {
    let repo = repo.trim();
    if repo.contains("://") || repo.starts_with("git@") {
        repo.to_string()
    } else {
        format!("https://github.com/{}", repo.trim_matches('/'))
    }
}

fn db_kind(database_type: &str) -> Option<&'static str> {
    Some(match database_type {
        "standalone-postgresql" => "postgres",
        "standalone-mysql" => "mysql",
        "standalone-mariadb" => "mariadb",
        "standalone-mongodb" => "mongodb",
        "standalone-redis" => "redis",
        "standalone-keydb" => "keydb",
        "standalone-dragonfly" => "dragonfly",
        "standalone-clickhouse" => "clickhouse",
        _ => return None,
    })
}

fn some(s: Option<&String>) -> Option<&str> {
    s.map(|s| s.trim()).filter(|s| !s.is_empty())
}

impl Application {
    fn source(&self) -> Result<(String, String, String), String> {
        if let Some(image) = some(self.docker_registry_image_name.as_ref()) {
            let tag = some(self.docker_registry_image_tag.as_ref()).unwrap_or("latest");
            return Ok(("image".into(), format!("{image}:{tag}"), String::new()));
        }
        match self.build_pack.as_str() {
            "dockercompose" => Err(
                "Docker Compose: Coolify's files use its own variables. Paste the file into a new Compose App.".into(),
            ),
            "nixpacks" | "railpack" | "static" | "dockerfile" => {
                let repo = some(self.git_repository.as_ref())
                    .ok_or_else(|| "No Git repository or image to start from.".to_string())?;
                let branch = some(self.git_branch.as_ref()).unwrap_or("main");
                Ok(("git".into(), git_url(repo), branch.into()))
            }
            other => Err(format!("Build pack {other} is not one Roolify builds.")),
        }
    }

    /// The Build drawer's base directory and Dockerfile, both relative to
    /// the repository as Roolify takes them.
    fn build(&self) -> (String, String) {
        let dir = some(self.base_directory.as_ref())
            .unwrap_or_default()
            .trim_matches('/')
            .to_string();
        let dockerfile = match some(self.dockerfile_location.as_ref()) {
            Some(d) if self.build_pack == "dockerfile" => d.trim_start_matches('/'),
            _ => "",
        };
        let dockerfile = if dockerfile == "Dockerfile" {
            ""
        } else {
            dockerfile
        };
        (dir, dockerfile.to_string())
    }
}

/// Turn what was read into items and skips. Slugs are made free of what
/// exists already and of each other.
///
/// # Errors
/// Database failure.
pub async fn plan(db: &DatabaseConnection, inv: Inventory) -> Result<Plan, sea_orm::DbErr> {
    // Coolify's environment id to (project name, project slug, env slug).
    let mut places: HashMap<i64, (String, String, String)> = HashMap::new();
    for (p, envs) in &inv.projects {
        for e in envs {
            places.insert(
                e.id,
                (p.name.clone(), slugify(&p.name, 32), slugify(&e.name, 32)),
            );
        }
    }
    let place = |env: Option<i64>| {
        env.and_then(|e| places.get(&e).cloned())
            .unwrap_or_else(|| {
                (
                    "Default".into(),
                    "default".into(),
                    crate::models::environments::DEFAULT_NAME.into(),
                )
            })
    };
    let mut items = Vec::new();
    let mut skipped = Vec::new();
    let mut taken = HashSet::new();
    for (a, envs) in inv.applications {
        let source = match a.source() {
            Ok(s) => s,
            Err(reason) => {
                skipped.push(Skipped {
                    name: a.name.clone(),
                    reason,
                });
                continue;
            }
        };
        let (project_name, project, environment) = place(a.environment_id);
        let slug = free_slug(db, &slugify(&a.name, 29), &mut taken).await?;
        let mut notes = Vec::new();
        let (domains, dropped) = routes(a.fqdn.as_deref().unwrap_or_default());
        if dropped {
            notes.push("Its sslip.io address stays behind; Roolify gives it a new one.".into());
        }
        let (env, env_notes) = variables(envs);
        notes.extend(env_notes);
        let commands: Vec<&str> = [&a.install_command, &a.build_command, &a.start_command]
            .into_iter()
            .filter_map(|c| some(c.as_ref()))
            .collect();
        if !commands.is_empty() {
            notes.push(format!(
                "Custom commands stay behind ({}): Roolify builds with Railpack or the Dockerfile; set RAILPACK_ build args if needed.",
                commands.join("; ")
            ));
        }
        let port = a
            .ports_exposes
            .as_deref()
            .unwrap_or_default()
            .split(',')
            .next()
            .unwrap_or_default()
            .trim()
            .to_string();
        let health_path = if a.health_check_enabled {
            some(a.health_check_path.as_ref())
                .unwrap_or_default()
                .to_string()
        } else {
            String::new()
        };
        let main = domains.iter().position(|d| !d.contains('/'));
        let domain = main.map(|i| domains[i].clone()).unwrap_or_default();
        let more: Vec<&str> = domains
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != main)
            .map(|(_, d)| d.as_str())
            .collect();
        let (kind, from, branch) = source;
        let what = if kind == "image" {
            format!("Image {from}")
        } else {
            format!("Git {from} ({branch})")
        };
        let form = apps::AppForm {
            slug: slug.clone(),
            source: kind.clone(),
            image: if kind == "image" {
                from.clone()
            } else {
                String::new()
            },
            git_url: if kind == "git" { from } else { String::new() },
            git_branch: branch,
            port,
            domain,
            domains: more.join("\n"),
            health_path,
            ..Default::default()
        };
        items.push(Item {
            key: a.uuid.clone(),
            name: a.name.clone(),
            project,
            environment,
            slug,
            what,
            domains,
            vars: env.len(),
            notes,
            make: Make::App {
                build: a.build(),
                form: Box::new(form),
                env,
            },
            project_name,
        });
    }
    for d in inv.databases {
        let Some(kind) = db_kind(&d.database_type).and_then(databases::find) else {
            let label = d.database_type.trim_start_matches("standalone-");
            skipped.push(Skipped {
                name: d.name.clone(),
                reason: if label == "sqlite" {
                    "SQLite lives in a file of its App: copy the file into a volume.".into()
                } else {
                    format!("{label} is not a database Roolify runs.")
                },
            });
            continue;
        };
        let image = match d.image.trim() {
            "" => kind.image.to_string(),
            i => i.to_string(),
        };
        if let Err(e) = apps::validate_image(&image) {
            skipped.push(Skipped {
                name: d.name.clone(),
                reason: format!("Its image: {e}"),
            });
            continue;
        }
        let (project_name, project, environment) = place(d.environment_id);
        let slug = free_slug(db, &slugify(&d.name, 29), &mut taken).await?;
        let mut notes =
            vec!["Starts empty with a new password: load the data with a dump import, then point Apps at it.".to_string()];
        if d.is_public {
            notes.push("Its public port stays closed; an Admin opens it from the Overview.".into());
        }
        items.push(Item {
            key: d.uuid.clone(),
            name: d.name.clone(),
            project,
            environment,
            slug,
            what: format!("{} {image}", kind.label),
            domains: Vec::new(),
            vars: 0,
            notes,
            make: Make::Database {
                kind: kind.kind,
                image,
            },
            project_name,
        });
    }
    Ok(Plan {
        items,
        skipped,
        host: inv.host,
    })
}

/// The variables Roolify takes, and notes on the ones it leaves.
fn variables(envs: Vec<EnvVar>) -> (Vec<(String, String)>, Vec<String>) {
    let mut out: Vec<(String, String)> = Vec::new();
    let (mut hidden, mut bad, mut build_only) = (Vec::new(), Vec::new(), Vec::new());
    for v in envs.into_iter().filter(|v| !v.is_preview) {
        // real_value resolves Coolify's {{project.X}} references.
        let Some(value) = v.real_value.or(v.value) else {
            hidden.push(v.key);
            continue;
        };
        if crate::models::env_vars::validate_key(&v.key).is_err() {
            bad.push(v.key);
        } else if v.is_runtime == Some(false) {
            build_only.push(v.key);
        } else if !out.iter().any(|(k, _)| *k == v.key) {
            out.push((v.key, value));
        }
    }
    let mut notes = Vec::new();
    if !hidden.is_empty() {
        notes.push(format!(
            "Coolify hid the value of {}: use a token with read:sensitive, or set them after.",
            hidden.join(", ")
        ));
    }
    if !bad.is_empty() {
        notes.push(format!(
            "{} stay behind: Roolify names are upper-case.",
            bad.join(", ")
        ));
    }
    if !build_only.is_empty() {
        notes.push(format!(
            "{} only reached the build: add them as build args or secrets.",
            build_only.join(", ")
        ));
    }
    (out, notes)
}

/// `base`, or `base-2`, `base-3`…: the first no component, App or other
/// item of this plan has.
async fn free_slug(
    db: &DatabaseConnection,
    base: &str,
    taken: &mut HashSet<String>,
) -> Result<String, sea_orm::DbErr> {
    for n in 1.. {
        let slug = if n == 1 {
            base.to_string()
        } else {
            format!("{base}-{n}")
        };
        if !taken.contains(&slug)
            && !apps::Model::slug_taken(db, &slug, None).await?
            && groups::find_by_slug(db, &slug).await?.is_none()
        {
            taken.insert(slug.clone());
            return Ok(slug);
        }
    }
    unreachable!()
}

struct Stored {
    owner: i64,
    at: Instant,
    plan: Plan,
}

// ponytail: in-process store; a restart drops open previews, which the
// Admin reads again in a few seconds.
static PLANS: LazyLock<Mutex<HashMap<String, Stored>>> = LazyLock::new(Default::default);

fn plans() -> std::sync::MutexGuard<'static, HashMap<String, Stored>> {
    PLANS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Keep `plan` for user `owner`; returns its id.
#[must_use]
pub fn keep(owner: i64, plan: Plan) -> String {
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut all = plans();
    all.retain(|_, s| s.at.elapsed() < PLAN_TTL);
    all.insert(
        id.clone(),
        Stored {
            owner,
            at: Instant::now(),
            plan,
        },
    );
    id
}

/// The plan `id` of `owner`, still fresh.
#[must_use]
pub fn peek(owner: i64, id: &str) -> Option<Plan> {
    plans()
        .get(id)
        .filter(|s| s.owner == owner && s.at.elapsed() < PLAN_TTL)
        .map(|s| s.plan.clone())
}

/// Take the plan `id` of `owner` out: it runs once.
#[must_use]
pub fn take(owner: i64, id: &str) -> Option<Plan> {
    let mut all = plans();
    match all.get(id) {
        Some(s) if s.owner == owner && s.at.elapsed() < PLAN_TTL => all.remove(id).map(|s| s.plan),
        _ => None,
    }
}
