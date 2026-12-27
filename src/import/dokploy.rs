//! Import from Dokploy: read its REST API once (`project.all`, then each
//! service's `one`) with an API key the Admin pastes and nobody stores, and
//! turn its applications, Compose services and databases into a plan.
//! `read` does the requests; `plan` is a pure function of what was read.

use std::{
    collections::{BTreeSet, HashMap},
    sync::LazyLock,
    time::Duration,
};

use reqwest::{header::HeaderValue, Url};
use serde::{
    de::{DeserializeOwned, IgnoredAny},
    Deserialize,
};

use super::{slugify, variables, Item, Make, Plan, Skipped, Source, Var};
use crate::models::{apps, databases};

/// Largest answer read from Dokploy, per request.
const MAX_BODY: usize = 16 << 20;

#[derive(Deserialize)]
struct Project {
    /// `None` from a Dokploy older than v0.25, which had no environments.
    environments: Option<Vec<Services>>,
}

/// One environment of `project.all`: ids and names only.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Services {
    applications: Vec<Ref>,
    compose: Vec<Ref>,
    postgres: Vec<Ref>,
    mysql: Vec<Ref>,
    mariadb: Vec<Ref>,
    mongo: Vec<Ref>,
    redis: Vec<Ref>,
    libsql: Vec<Ref>,
}

#[derive(Deserialize)]
struct Ref {
    #[serde(
        alias = "applicationId",
        alias = "composeId",
        alias = "postgresId",
        alias = "mysqlId",
        alias = "mariadbId",
        alias = "mongoId",
        alias = "redisId",
        alias = "libsqlId"
    )]
    id: String,
    name: String,
}

/// The environment a service's `one` answer carries, with its project:
/// both hold the variables `${{environment.X}}` and `${{project.X}}` name.
#[derive(Deserialize, Default)]
#[serde(default)]
struct Place {
    name: String,
    env: Option<String>,
    project: Owner,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Owner {
    name: String,
    env: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Application {
    application_id: String,
    name: String,
    env: Option<String>,
    build_args: Option<String>,
    build_secrets: Option<String>,
    source_type: String,
    build_type: String,
    owner: Option<String>,
    repository: Option<String>,
    branch: Option<String>,
    build_path: Option<String>,
    gitlab_owner: Option<String>,
    gitlab_repository: Option<String>,
    gitlab_path_namespace: Option<String>,
    gitlab_branch: Option<String>,
    gitlab_build_path: Option<String>,
    gitlab: Option<Provider>,
    bitbucket_owner: Option<String>,
    bitbucket_repository: Option<String>,
    bitbucket_repository_slug: Option<String>,
    bitbucket_branch: Option<String>,
    bitbucket_build_path: Option<String>,
    gitea_owner: Option<String>,
    gitea_repository: Option<String>,
    gitea_branch: Option<String>,
    gitea_build_path: Option<String>,
    gitea: Option<Provider>,
    custom_git_url: Option<String>,
    custom_git_branch: Option<String>,
    custom_git_build_path: Option<String>,
    #[serde(rename = "customGitSSHKeyId")]
    custom_git_ssh_key_id: Option<String>,
    docker_image: Option<String>,
    registry_url: Option<String>,
    username: Option<String>,
    dockerfile: Option<String>,
    docker_context_path: Option<String>,
    docker_build_stage: Option<String>,
    command: Option<String>,
    args: Option<Vec<String>>,
    replicas: Option<i64>,
    domains: Vec<Domain>,
    mounts: Vec<Mount>,
    ports: Vec<Port>,
    /// Counted, never kept: basic auth rows hold passwords.
    redirects: Vec<IgnoredAny>,
    security: Vec<IgnoredAny>,
    environment: Place,
    /// Every other field's name and whether it is set; no value is kept
    /// (the registry `password` lands here). `*Swarm` ones become a note.
    #[serde(flatten)]
    rest: HashMap<String, Option<IgnoredAny>>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Provider {
    gitlab_url: Option<String>,
    gitea_url: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Domain {
    host: String,
    path: Option<String>,
    port: Option<i64>,
    service_name: Option<String>,
    domain_type: Option<String>,
    certificate_type: Option<String>,
    custom_cert_resolver: Option<String>,
    custom_entrypoint: Option<String>,
    internal_path: Option<String>,
    strip_path: bool,
    middlewares: Option<Vec<String>>,
    forward_auth_enabled: bool,
    enabled: Option<bool>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Mount {
    mount_path: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Port {
    published_port: Option<i64>,
    target_port: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Database {
    #[serde(
        alias = "postgresId",
        alias = "mysqlId",
        alias = "mariadbId",
        alias = "mongoId",
        alias = "redisId"
    )]
    id: String,
    name: String,
    /// Its host name on Dokploy's network, which Apps' URLs name.
    app_name: String,
    docker_image: Option<String>,
    external_port: Option<i64>,
    environment: Place,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Compose {
    compose_id: String,
    name: String,
    source_type: String,
    compose_type: String,
    compose_file: Option<String>,
    compose_path: Option<String>,
    env: Option<String>,
    domains: Vec<Domain>,
    mounts: Vec<Mount>,
    environment: Place,
}

/// Everything read from Dokploy.
pub struct Inventory {
    host: String,
    applications: Vec<Application>,
    compose: Vec<Compose>,
    /// With the Roolify catalog kind.
    databases: Vec<(&'static str, Database)>,
    /// Services not read because nothing of them comes over.
    skipped: Vec<Skipped>,
}

/// The base URL as typed, with or without Dokploy's `/api`.
///
/// # Errors
/// Not an http(s) URL, or one with a login, query or fragment.
pub fn base_url(typed: &str) -> Result<Url, String> {
    let bad = || "Enter Dokploy's address, starting with http:// or https://.".to_string();
    let mut u = Url::parse(typed.trim()).map_err(|_| bad())?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return Err(bad());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("Leave the login out of the address; paste the API key below.".into());
    }
    if u.query().is_some() || u.fragment().is_some() {
        return Err("Enter the address without ? or #.".into());
    }
    let path = u.path().trim_end_matches('/');
    let path = path.strip_suffix("/api").unwrap_or(path).to_string();
    u.set_path(&format!("{path}/api/"));
    Ok(u)
}

struct Dokploy {
    http: reqwest::Client,
    base: Url,
    key: HeaderValue,
}

impl Dokploy {
    /// One GET of a query procedure, its one input in the query string.
    /// Errors say what failed in words, without the key or the body.
    async fn get<T: DeserializeOwned>(
        &self,
        procedure: &str,
        input: Option<(&str, &str)>,
    ) -> Result<T, String> {
        let mut url = self
            .base
            .join(procedure)
            .map_err(|_| format!("bad procedure {procedure}"))?;
        if let Some((name, value)) = input {
            url.query_pairs_mut().append_pair(name, value);
        }
        let mut res = self
            .http
            .get(url)
            .header("x-api-key", self.key.clone())
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "Dokploy did not answer in time.".to_string()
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
        if matches!(
            status,
            reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN
        ) {
            return Err("Dokploy refused the API key. Create one in Dokploy under Settings > Profile > API/CLI Keys, as an owner or admin of the organization.".into());
        }
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err("Dokploy is limiting requests: try again in a minute.".into());
        }
        if status.is_redirection() {
            return Err(format!(
                "Dokploy answered {status} to /api/{procedure}: enter the address the browser ends up on."
            ));
        }
        if !status.is_success() {
            return Err(format!("Dokploy answered {status} to /api/{procedure}."));
        }
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|e| e.without_url().to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY {
                return Err(format!(
                    "Dokploy's answer to /api/{procedure} is too large."
                ));
            }
        }
        serde_json::from_slice(&body).map_err(|_| {
            format!("Dokploy's answer to /api/{procedure} is not what its API returns.")
        })
    }
}

/// Read Dokploy's projects and every service in them with `key`, used for
/// these requests only.
///
/// # Errors
/// What went wrong, in words for the form.
pub async fn read(base: Url, key: &str) -> Result<Inventory, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Paste an API key from Dokploy.".into());
    }
    let mut key = HeaderValue::from_str(key)
        .map_err(|_| "That API key holds characters Dokploy never puts in one.".to_string())?;
    key.set_sensitive(true);
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("roolify/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("HTTPS client: {}", e.without_url()))?;
    let mut inv = Inventory {
        host: base.host_str().unwrap_or_default().to_string(),
        applications: Vec::new(),
        compose: Vec::new(),
        databases: Vec::new(),
        skipped: Vec::new(),
    };
    let d = Dokploy { http, base, key };
    for p in d.get::<Vec<Project>>("project.all", None).await? {
        let Some(envs) = p.environments else {
            return Err(
                "This Dokploy predates environments: update it to v0.25 or later, then import."
                    .into(),
            );
        };
        for e in envs {
            for r in e.applications {
                let one = ("applicationId", r.id.as_str());
                inv.applications
                    .push(d.get("application.one", Some(one)).await?);
            }
            for r in e.compose {
                let one = ("composeId", r.id.as_str());
                inv.compose.push(d.get("compose.one", Some(one)).await?);
            }
            for (kind, service, refs) in [
                ("postgres", "postgres", e.postgres),
                ("mysql", "mysql", e.mysql),
                ("mariadb", "mariadb", e.mariadb),
                ("mongodb", "mongo", e.mongo),
                ("redis", "redis", e.redis),
            ] {
                for r in refs {
                    let id = format!("{service}Id");
                    let one = (id.as_str(), r.id.as_str());
                    inv.databases
                        .push((kind, d.get(&format!("{service}.one"), Some(one)).await?));
                }
            }
            inv.skipped.extend(e.libsql.into_iter().map(|r| Skipped {
                name: r.name,
                reason: "libSQL is not a database Roolify runs.".into(),
            }));
        }
    }
    Ok(inv)
}

fn some(s: Option<&String>) -> Option<&str> {
    s.map(|s| s.trim()).filter(|s| !s.is_empty())
}

/// `KEY=VALUE` lines as Dokploy reads them: node's `dotenv.parse`, which
/// takes quotes off and expands nothing. A later key wins.
fn dotenv(text: Option<&str>) -> Vec<(String, String)> {
    static LINE: LazyLock<regex::Regex> = LazyLock::new(|| {
        regex::Regex::new(
            r#"(?m)^\s*(?:export\s+)?([A-Za-z0-9_.-]+)(?:\s*=\s*?|:\s+?)(\s*'(?:\\'|[^'])*'|\s*"(?:\\"|[^"])*"|\s*`(?:\\`|[^`])*`|[^#\r\n]+)?\s*(?:#.*)?$"#,
        )
        .unwrap()
    });
    let text = text
        .unwrap_or_default()
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut out: Vec<(String, String)> = Vec::new();
    for c in LINE.captures_iter(&text) {
        let raw = c.get(2).map_or("", |m| m.as_str()).trim();
        let quote = raw.chars().next().filter(|q| matches!(q, '\'' | '"' | '`'));
        let mut value = match quote {
            Some(q) if raw.len() >= 2 && raw.ends_with(q) => raw[1..raw.len() - 1].to_string(),
            _ => raw.to_string(),
        };
        if quote == Some('"') {
            value = value.replace("\\n", "\n").replace("\\r", "\r");
        }
        let key = c[1].to_string();
        match out.iter_mut().find(|(k, _)| *k == key) {
            Some(slot) => slot.1 = value,
            None => out.push((key, value)),
        }
    }
    out
}

/// `value` with Dokploy's `${{project.X}}` and `${{environment.X}}` filled
/// in; `None` when one names nothing (Dokploy refuses to deploy then) or
/// is another kind, such as a vault reference.
fn resolve(
    value: &str,
    project: &[(String, String)],
    environment: &[(String, String)],
) -> Option<String> {
    static REF: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r"\$\{\{(.*?)\}\}").unwrap());
    let find = |vars: &[(String, String)], k: &str| {
        vars.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone())
    };
    let mut whole = true;
    let out = REF.replace_all(value, |c: &regex::Captures| {
        let found = match c[1].split_once('.') {
            Some(("project", k)) => find(project, k),
            Some(("environment", k)) => find(environment, k),
            _ => None,
        };
        found.unwrap_or_else(|| {
            whole = false;
            String::new()
        })
    });
    whole.then(|| out.into_owned())
}

fn vars(text: Option<&String>, place: &Place, runtime: bool) -> Vec<Var> {
    let project = dotenv(place.project.env.as_deref());
    let environment = dotenv(place.env.as_deref());
    dotenv(text.map(String::as_str))
        .into_iter()
        .map(|(key, value)| Var {
            value: resolve(&value, &project, &environment),
            key,
            runtime,
        })
        .collect()
}

/// Project name, project slug and environment slug.
fn place(p: &Place) -> (String, String, String) {
    let env = if p.name.trim().is_empty() {
        crate::models::environments::DEFAULT_NAME.to_string()
    } else {
        slugify(&p.name, 32)
    };
    (p.project.name.clone(), slugify(&p.project.name, 32), env)
}

/// The enabled domains as Roolify routes (`host` or `host/path`) with
/// their ports, and notes on what Dokploy's Traefik did that Caddy will
/// not. Dokploy's generated traefik.me names point at the old server and
/// are dropped; Roolify gives every App its own.
fn routes(domains: &[Domain]) -> (Vec<(String, &Domain)>, Option<i64>, Vec<String>) {
    let mut out: Vec<(String, &Domain)> = Vec::new();
    let mut dropped = None;
    let mut traefik = BTreeSet::new();
    for d in domains {
        if d.enabled == Some(false) || d.domain_type.as_deref() == Some("preview") {
            continue;
        }
        let host = d.host.trim().to_ascii_lowercase();
        if host.is_empty() {
            continue;
        }
        if [".traefik.me", ".sslip.io", ".nip.io"]
            .iter()
            .any(|s| host.ends_with(s))
        {
            dropped = dropped.or(Some(d.port));
            continue;
        }
        for m in d.middlewares.iter().flatten() {
            traefik.insert(format!("middleware {m}"));
        }
        if d.strip_path {
            traefik.insert("strip path".into());
        }
        if let Some(p) = some(d.internal_path.as_ref()).filter(|p| *p != "/") {
            traefik.insert(format!("internal path {p}"));
        }
        if d.certificate_type.as_deref() == Some("custom") {
            let resolver = some(d.custom_cert_resolver.as_ref()).unwrap_or("custom");
            traefik.insert(format!("certificate resolver {resolver}"));
        }
        if let Some(e) = some(d.custom_entrypoint.as_ref()) {
            traefik.insert(format!("entrypoint {e}"));
        }
        if d.forward_auth_enabled {
            traefik.insert("forward auth".into());
        }
        let path = some(d.path.as_ref())
            .unwrap_or_default()
            .trim_end_matches('/');
        let route = format!("{host}{path}");
        if !out.iter().any(|(r, _)| *r == route) {
            out.push((route, d));
        }
    }
    let mut notes = Vec::new();
    if dropped.is_some() {
        notes.push("Its traefik.me address stays behind; Roolify gives it a new one.".into());
    }
    if !traefik.is_empty() {
        notes.push(format!(
            "Traefik settings stay behind: {}.",
            traefik.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    (out, dropped.flatten(), notes)
}

fn mounts_note(mounts: &[Mount]) -> Option<String> {
    if mounts.is_empty() {
        return None;
    }
    let paths: Vec<&str> = mounts
        .iter()
        .map(|m| some(m.mount_path.as_ref()).unwrap_or("?"))
        .collect();
    Some(format!(
        "Mounts stay behind, data included: {}. Add volumes in Roolify, then copy the data.",
        paths.join(", ")
    ))
}

fn join_path(parts: &[&str]) -> String {
    parts
        .iter()
        .flat_map(|p| p.split('/'))
        .filter(|p| !p.is_empty() && *p != ".")
        .collect::<Vec<_>>()
        .join("/")
}

impl Application {
    /// ("image" or "git", image or URL, branch, build path), or why it
    /// stays.
    fn source(&self) -> Result<(&'static str, String, String, String), String> {
        let git = |base: &str, path: String, branch: Option<&String>, dir: Option<&String>| {
            if path.split('/').filter(|p| !p.is_empty()).count() < 2 {
                return Err("No Git repository or image to start from.".to_string());
            }
            Ok((
                "git",
                format!("{}/{}", base.trim_end_matches('/'), path.trim_matches('/')),
                some(branch).unwrap_or("main").to_string(),
                join_path(&[some(dir).unwrap_or_default()]),
            ))
        };
        let pair = |o: Option<&String>, r: Option<&String>| {
            format!(
                "{}/{}",
                some(o).unwrap_or_default(),
                some(r).unwrap_or_default()
            )
        };
        match self.source_type.as_str() {
            "docker" => some(self.docker_image.as_ref())
                .map(|i| ("image", i.to_string(), String::new(), String::new()))
                .ok_or_else(|| "No image to start from.".to_string()),
            "github" => git(
                "https://github.com",
                pair(self.owner.as_ref(), self.repository.as_ref()),
                self.branch.as_ref(),
                self.build_path.as_ref(),
            ),
            "gitlab" => git(
                self.gitlab
                    .as_ref()
                    .and_then(|g| some(g.gitlab_url.as_ref()))
                    .unwrap_or("https://gitlab.com"),
                some(self.gitlab_path_namespace.as_ref()).map_or_else(
                    || pair(self.gitlab_owner.as_ref(), self.gitlab_repository.as_ref()),
                    str::to_string,
                ),
                self.gitlab_branch.as_ref(),
                self.gitlab_build_path.as_ref(),
            ),
            "bitbucket" => git(
                "https://bitbucket.org",
                pair(
                    self.bitbucket_owner.as_ref(),
                    self.bitbucket_repository_slug
                        .as_ref()
                        .or(self.bitbucket_repository.as_ref()),
                ),
                self.bitbucket_branch.as_ref(),
                self.bitbucket_build_path.as_ref(),
            ),
            "gitea" => git(
                self.gitea
                    .as_ref()
                    .and_then(|g| some(g.gitea_url.as_ref()))
                    .unwrap_or("https://gitea.com"),
                pair(self.gitea_owner.as_ref(), self.gitea_repository.as_ref()),
                self.gitea_branch.as_ref(),
                self.gitea_build_path.as_ref(),
            ),
            "git" => some(self.custom_git_url.as_ref())
                .map(|u| {
                    (
                        "git",
                        u.to_string(),
                        some(self.custom_git_branch.as_ref()).unwrap_or("main").to_string(),
                        join_path(&[some(self.custom_git_build_path.as_ref()).unwrap_or_default()]),
                    )
                })
                .ok_or_else(|| "No Git repository or image to start from.".to_string()),
            "drop" => Err("Its code was uploaded to Dokploy as a zip: there is no repository or image to build from. Push it to Git, then add it.".into()),
            other => Err(format!("Source {other} is not one Roolify reads.")),
        }
    }

    /// The Build drawer's base directory and Dockerfile. Dokploy builds a
    /// Dockerfile in its own folder, so that folder is Roolify's base.
    fn build(&self, dir: &str, notes: &mut Vec<String>) -> (String, String) {
        if self.source_type == "docker" {
            return (String::new(), String::new());
        }
        if self.build_type != "dockerfile" {
            let by = match self.build_type.as_str() {
                "railpack" => None,
                "nixpacks" => Some("Nixpacks"),
                "heroku_buildpacks" => Some("Heroku buildpacks"),
                "paketo_buildpacks" => Some("Paketo buildpacks"),
                "static" => Some("its static builder"),
                other => Some(other),
            };
            if let Some(by) = by {
                notes.push(format!("Dokploy built it with {by}; Roolify builds with Railpack, or with the repository's Dockerfile when it has one."));
            }
            return (dir.to_string(), String::new());
        }
        let file = join_path(&[some(self.dockerfile.as_ref()).unwrap_or("Dockerfile")]);
        let (sub, file) = file.rsplit_once('/').unwrap_or(("", file.as_str()));
        let base = join_path(&[dir, sub]);
        if let Some(ctx) = some(self.docker_context_path.as_ref()) {
            notes.push(format!(
                "Its build context {ctx} stays behind: Roolify builds in /{base}."
            ));
        }
        if let Some(stage) = some(self.docker_build_stage.as_ref()) {
            notes.push(format!(
                "Its build stage {stage} stays behind: Roolify builds the Dockerfile's last stage."
            ));
        }
        let file = if file == "Dockerfile" { "" } else { file };
        (base, file.to_string())
    }
}

/// Turn what was read into items and skips. Slugs are the wanted ones;
/// the core settles them against what exists.
#[must_use]
pub fn plan(inv: Inventory) -> Plan {
    let mut items = Vec::new();
    let mut skipped = inv.skipped;
    // Dokploy's host name of each database, to link the variables that
    // reach it to the database it becomes.
    let hosts: Vec<(String, String, String)> = inv
        .databases
        .iter()
        .filter(|(_, d)| !d.app_name.is_empty())
        .map(|(_, d)| (d.app_name.clone(), d.id.clone(), d.name.clone()))
        .collect();
    for a in inv.applications {
        match application(a, &hosts) {
            Ok(item) => items.push(item),
            Err(s) => skipped.push(s),
        }
    }
    for c in inv.compose {
        match compose(c) {
            Ok(item) => items.push(item),
            Err(s) => skipped.push(s),
        }
    }
    for (kind, d) in inv.databases {
        match database(kind, d) {
            Ok(item) => items.push(item),
            Err(s) => skipped.push(s),
        }
    }
    Plan {
        source: Source::Dokploy,
        host: inv.host,
        items,
        skipped,
        plain_http: Vec::new(),
    }
}

fn application(a: Application, hosts: &[(String, String, String)]) -> Result<Item, Skipped> {
    let (kind, from, branch, dir) = a.source().map_err(|reason| Skipped {
        name: a.name.clone(),
        reason,
    })?;
    let (project_name, project, environment) = place(&a.environment);
    let mut notes = Vec::new();
    let (routes, dropped_port, route_notes) = routes(&a.domains);
    notes.extend(route_notes);
    // The container port: the domains', else the published one's target.
    let port = routes
        .iter()
        .find_map(|(_, d)| d.port)
        .or(dropped_port)
        .or_else(|| a.ports.iter().find_map(|p| p.target_port))
        .filter(|p| (1..=65535).contains(p));
    for (route, d) in &routes {
        if let Some(p) = d.port.filter(|p| Some(*p) != port) {
            notes.push(format!(
                "Dokploy sent {route} to port {p}; Roolify sends every domain of an App to port {}.",
                port.unwrap_or_default()
            ));
        }
    }
    for p in a.ports.iter().filter_map(|p| p.published_port) {
        notes.push(format!(
            "Its published port {p} stays closed: Roolify reaches Apps through their domains."
        ));
    }
    let mut env = vars(a.env.as_ref(), &a.environment, true);
    env.extend(vars(a.build_args.as_ref(), &a.environment, false));
    env.extend(vars(a.build_secrets.as_ref(), &a.environment, false));
    // A variable whose URL names a database of this Dokploy follows that
    // database: the old address and password stop working.
    let mut links = Vec::new();
    env.retain(|v| {
        let host = v
            .value
            .as_deref()
            .and_then(|s| Url::parse(s).ok())
            .and_then(|u| u.host_str().map(str::to_string));
        match hosts.iter().find(|(h, _, _)| Some(h) == host.as_ref()) {
            Some((_, key, name)) if v.runtime => {
                notes.push(format!(
                    "{} now points at {name} once it is imported.",
                    v.key
                ));
                links.push((v.key.clone(), key.clone()));
                false
            }
            _ => true,
        }
    });
    let (env, env_notes) = variables(env);
    notes.extend(env_notes);
    let build = a.build(&dir, &mut notes);
    if kind == "image" && some(a.username.as_ref()).is_some() {
        let registry = some(a.registry_url.as_ref()).unwrap_or("its registry");
        notes.push(format!(
            "Its login to {registry} stays behind: add it under Settings > Registries before deploying."
        ));
    }
    if let Some(via) = match a.source_type.as_str() {
        "github" => Some("GitHub"),
        "gitlab" => Some("GitLab"),
        "bitbucket" => Some("Bitbucket"),
        "gitea" => Some("Gitea"),
        _ => None,
    } {
        notes.push(format!("Dokploy reached it through its {via} connection; Roolify clones the public HTTPS URL. If the repository is private, switch it to the SSH URL to get a deploy key."));
    }
    if some(a.custom_git_ssh_key_id.as_ref()).is_some() {
        notes.push("Dokploy cloned it with an SSH key it holds: give Roolify a deploy key for the repository.".into());
    }
    let command: Vec<&str> = some(a.command.as_ref())
        .into_iter()
        .chain(a.args.iter().flatten().map(String::as_str))
        .collect();
    if !command.is_empty() {
        notes.push(format!(
            "Its command ({}) stays behind: set it on the component if the image needs it.",
            command.join(" ")
        ));
    }
    if let Some(n) = a.replicas.filter(|n| *n > 1) {
        notes.push(format!(
            "Dokploy ran {n} replicas; Roolify runs one container per component."
        ));
    }
    let swarm: BTreeSet<&str> = a
        .rest
        .iter()
        .filter(|(k, v)| k.ends_with("Swarm") && v.is_some())
        .map(|(k, _)| k.as_str())
        .collect();
    if !swarm.is_empty() {
        notes.push(format!(
            "Swarm settings stay behind: {}.",
            swarm.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    notes.extend(mounts_note(&a.mounts));
    if !a.security.is_empty() {
        notes.push("Its basic auth users stay behind.".into());
    }
    if !a.redirects.is_empty() {
        notes.push(format!(
            "Its {} redirect rule(s) stay behind.",
            a.redirects.len()
        ));
    }
    let main = routes.iter().position(|(r, _)| !r.contains('/'));
    let domain = main.map(|i| routes[i].0.clone()).unwrap_or_default();
    let more: Vec<&str> = routes
        .iter()
        .enumerate()
        .filter(|(i, _)| Some(*i) != main)
        .map(|(_, (r, _))| r.as_str())
        .collect();
    let role = if port.is_none() && routes.is_empty() {
        notes.push("No domain or port in Dokploy: it comes over as a worker. Give it a port to serve HTTP.".into());
        "worker"
    } else {
        ""
    };
    let what = if kind == "image" {
        format!("Image {from}")
    } else {
        format!("Git {from} ({branch})")
    };
    let slug = slugify(&a.name, 29);
    let form = apps::AppForm {
        slug: slug.clone(),
        source: kind.into(),
        image: if kind == "image" {
            from.clone()
        } else {
            String::new()
        },
        git_url: if kind == "git" { from } else { String::new() },
        git_branch: branch,
        port: port.map(|p| p.to_string()).unwrap_or_default(),
        domain,
        domains: more.join("\n"),
        role: role.into(),
        ..Default::default()
    };
    Ok(Item {
        key: a.application_id,
        name: a.name,
        project,
        environment,
        slug,
        what,
        domains: routes.into_iter().map(|(r, _)| r).collect(),
        vars: env.len(),
        notes,
        make: Make::App {
            form: Box::new(form),
            build,
            env,
            links,
        },
        project_name,
        app: String::new(),
        joins: None,
        imported: None,
    })
}

fn compose(c: Compose) -> Result<Item, Skipped> {
    let skip = |reason: String| Skipped {
        name: c.name.clone(),
        reason,
    };
    if c.source_type != "raw" {
        let path = some(c.compose_path.as_ref()).unwrap_or("docker-compose.yml");
        return Err(skip(format!(
            "Its Compose file {path} lives in Git: paste it into a new Compose App."
        )));
    }
    if c.compose_type == "stack" {
        return Err(skip("A Docker Swarm stack: Roolify runs Docker Compose. Paste the file into a new Compose App without its deploy: keys.".into()));
    }
    let yaml = some(c.compose_file.as_ref())
        .unwrap_or_default()
        .to_string();
    let services =
        crate::compose::services(&yaml).map_err(|e| skip(format!("Its Compose file: {e}")))?;
    let (project_name, project, environment) = place(&c.environment);
    let (env, mut notes) = variables(vars(c.env.as_ref(), &c.environment, true));
    let (routes, _, route_notes) = routes(&c.domains);
    notes.extend(route_notes);
    if !routes.is_empty() {
        let to: Vec<String> = routes
            .iter()
            .map(|(r, d)| {
                format!(
                    "{r} to {}:{}",
                    some(d.service_name.as_ref()).unwrap_or("?"),
                    d.port.unwrap_or_default()
                )
            })
            .collect();
        notes.push(format!(
            "Route {} from the App's Domains after deploying.",
            to.join(", ")
        ));
    }
    if yaml.contains("traefik.") {
        notes.push("Its traefik labels do nothing in Roolify, which routes with Caddy.".into());
    }
    notes.extend(mounts_note(&c.mounts));
    let slug = slugify(&c.name, 29);
    Ok(Item {
        key: c.compose_id,
        name: c.name,
        project,
        environment,
        slug,
        what: format!("Compose {}", services.join(", ")),
        domains: routes.into_iter().map(|(r, _)| r).collect(),
        vars: env.len(),
        notes,
        make: Make::Compose { yaml, env },
        project_name,
        app: String::new(),
        joins: None,
        imported: None,
    })
}

fn database(kind: &'static str, d: Database) -> Result<Item, Skipped> {
    let Some(k) = databases::find(kind) else {
        return Err(Skipped {
            name: d.name,
            reason: format!("{kind} is not a database Roolify runs."),
        });
    };
    let image = some(d.docker_image.as_ref()).unwrap_or(k.image).to_string();
    if let Err(e) = apps::validate_image(&image) {
        return Err(Skipped {
            name: d.name,
            reason: format!("Its image: {e}"),
        });
    }
    let (project_name, project, environment) = place(&d.environment);
    let mut notes = vec![
        "Starts empty with a new password: load the data with a dump import, then point Apps at it.".to_string(),
    ];
    if let Some(p) = d.external_port {
        notes.push(format!(
            "Its public port {p} stays closed; an Admin opens it from the Overview."
        ));
    }
    Ok(Item {
        key: d.id,
        slug: slugify(&d.name, 29),
        name: d.name,
        project,
        environment,
        what: format!("{} {image}", k.label),
        domains: Vec::new(),
        vars: 0,
        notes,
        make: Make::Database {
            kind: k.kind,
            image,
        },
        project_name,
        app: String::new(),
        joins: None,
        imported: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dotenv_reads_like_node_dotenv() {
        let got = dotenv(Some(
            "# comment\nA=1\nexport B = two words # tail\nC=\"x\\ny\"\nD='$HOME'\nE=\nA=again\nbad line\n",
        ));
        assert_eq!(
            got,
            [
                ("A".to_string(), "again".to_string()),
                ("B".into(), "two words".into()),
                ("C".into(), "x\ny".into()),
                ("D".into(), "$HOME".into()),
                ("E".into(), String::new()),
            ]
        );
    }

    #[test]
    fn references_resolve_or_leave_the_value_unset() {
        let p = vec![("K".to_string(), "pv".to_string())];
        let e = vec![("K".to_string(), "ev".to_string())];
        assert_eq!(
            resolve("a-${{project.K}}-${{environment.K}}", &p, &e).as_deref(),
            Some("a-pv-ev")
        );
        assert_eq!(resolve("${{project.NOPE}}", &p, &e), None);
        assert_eq!(resolve("${{vault.secret}}", &p, &e), None);
        assert_eq!(resolve("${PLAIN}", &p, &e).as_deref(), Some("${PLAIN}"));
    }
}
