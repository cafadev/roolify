//! Import from CapRover: log in once with the panel password the Admin
//! types, read the app definitions and projects, and turn them into a
//! plan. The password goes in the login body and is dropped right after;
//! the login token lives for these reads only. Data is not copied.
//!
//! The API shape follows caprover/caprover's `src/routes` and
//! `src/models/AppDefinition.ts`: every answer is HTTP 200 with
//! `{status, description, data}`, `status` 100 meaning success.

use std::{collections::HashMap, time::Duration};

use reqwest::Url;
use serde::Deserialize;
use serde_json::Value;

use super::{slugify, variables, Item, Make, Plan, Skipped, Source, Var};
use crate::models::{apps, databases};

/// Largest answer read from CapRover, per request.
const MAX_BODY: usize = 16 << 20;
/// The image CapRover runs in an App that was never deployed.
const PLACEHOLDER: &str = "caprover/caprover-placeholder-app:latest";
/// The host prefix CapRover gives every App on its overlay network.
const SERVICE_PREFIX: &str = "srv-captain--";

/// The dashboard address as typed, with or without CapRover's `/api/v2`
/// or its `#/` route.
///
/// # Errors
/// Not an http(s) URL, or one with a login or a query.
pub fn base_url(typed: &str) -> Result<Url, String> {
    let bad = || "Enter CapRover's address, starting with http:// or https://.".to_string();
    let mut u = Url::parse(typed.trim()).map_err(|_| bad())?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return Err(bad());
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Err("Leave the login out of the address; type the password below.".into());
    }
    if u.query().is_some() {
        return Err("Enter the address without ?.".into());
    }
    // The dashboard keeps its pages after #, as in /#/apps.
    u.set_fragment(None);
    let path = u.path().trim_end_matches('/');
    let path = path.strip_suffix("/api/v2").unwrap_or(path).to_string();
    u.set_path(&format!("{path}/"));
    Ok(u)
}

#[derive(Deserialize)]
struct Answer {
    status: i64,
    #[serde(default)]
    data: Value,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Definitions {
    app_definitions: Vec<AppDef>,
    root_domain: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Projects {
    projects: Vec<Project>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Project {
    id: String,
    name: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct AppDef {
    app_name: String,
    project_id: Option<String>,
    deployed_version: i64,
    not_expose_as_web_app: bool,
    has_persistent_data: bool,
    container_http_port: Option<u32>,
    captain_definition_relative_file_path: String,
    instance_count: i64,
    custom_domain: Vec<CustomDomain>,
    ports: Vec<Port>,
    volumes: Vec<Volume>,
    env_vars: Vec<EnvVar>,
    versions: Vec<Version>,
    app_push_webhook: Option<Webhook>,
    http_auth: Option<Value>,
    custom_nginx_config: Option<String>,
    redirect_domain: Option<String>,
    pre_deploy_function: Option<String>,
    service_update_override: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct CustomDomain {
    public_domain: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Port {
    container_port: Option<u32>,
    host_port: Option<u32>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Volume {
    container_path: String,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct EnvVar {
    key: String,
    value: String,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Version {
    version: i64,
    deployed_image_name: Option<String>,
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct Webhook {
    repo_info: Option<RepoInfo>,
}

/// CapRover sends the Git password and SSH key in clear: only whether
/// they were set is kept.
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
struct RepoInfo {
    repo: String,
    branch: String,
    #[serde(rename = "password", deserialize_with = "set")]
    has_password: bool,
    #[serde(rename = "sshKey", deserialize_with = "set")]
    has_ssh_key: bool,
}

fn set<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Option::<String>::deserialize(d)?.is_some_and(|s| !s.is_empty()))
}

/// Everything read from CapRover.
pub struct Inventory {
    host: String,
    root_domain: String,
    apps: Vec<AppDef>,
    projects: Vec<Project>,
}

struct CapRover {
    http: reqwest::Client,
    base: Url,
}

impl CapRover {
    /// One call under `/api/v2`: its `data` on success, `None` when the
    /// route does not exist. Errors say what failed in words, without
    /// the password, the token or the body.
    async fn call(
        &self,
        req: reqwest::RequestBuilder,
        path: &str,
    ) -> Result<Option<Value>, String> {
        let mut res = req
            .header("x-namespace", "captain")
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| {
                if e.is_timeout() {
                    "CapRover did not answer in time.".to_string()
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
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if status.is_redirection() {
            return Err(format!(
                "CapRover answered {status} to /api/v2/{path}: enter the address the browser ends up on."
            ));
        }
        if !status.is_success() {
            return Err(format!("CapRover answered {status} to /api/v2/{path}."));
        }
        let mut body = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(|e| e.without_url().to_string())? {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_BODY {
                return Err(format!("CapRover's answer to /api/v2/{path} is too large."));
            }
        }
        let answer: Answer = serde_json::from_slice(&body).map_err(|_| not_caprover(path))?;
        Ok(Some(match answer.status {
            100 => answer.data,
            1105 => return Err("CapRover refused the password.".into()),
            1114 => {
                return Err(
                    "CapRover asks for a one-time code: type the one its authenticator app shows."
                        .into(),
                )
            }
            1113 => {
                return Err(
                    "Too many wrong passwords: CapRover waits 30 seconds before the next try."
                        .into(),
                )
            }
            1102 | 1106 => {
                return Err("CapRover did not take its own login token. Try again.".into())
            }
            1101 => return Err("CapRover is still loading: try again in a moment.".into()),
            code => {
                return Err(format!(
                    "CapRover answered status {code} to /api/v2/{path}."
                ))
            }
        }))
    }

    fn url(&self, path: &str) -> Result<Url, String> {
        self.base
            .join(&format!("api/v2/{path}"))
            .map_err(|_| format!("bad path {path}"))
    }
}

fn not_caprover(path: &str) -> String {
    format!("The answer to /api/v2/{path} is not what CapRover returns.")
}

/// Log in with `password` (and `otp` when CapRover has two-factor on),
/// then read the app definitions and projects.
///
/// # Errors
/// What went wrong, in words for the form.
pub async fn read(base: Url, password: String, otp: &str) -> Result<Inventory, String> {
    if password.is_empty() {
        return Err("Type CapRover's panel password.".into());
    }
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("roolify/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("HTTPS client: {}", e.without_url()))?;
    let host = base.host_str().unwrap_or_default().to_string();
    let c = CapRover { http, base };

    let login = serde_json::json!({"password": password, "otpToken": otp.trim()}).to_string();
    drop(password);
    let req = c
        .http
        .post(c.url("login")?)
        .header("content-type", "application/json")
        .body(login);
    let data = c
        .call(req, "login")
        .await?
        .ok_or_else(|| not_caprover("login"))?;
    let token = data["token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .ok_or_else(|| not_caprover("login"))?
        .to_string();

    let get = |path: &str| -> Result<reqwest::RequestBuilder, String> {
        Ok(c.http.get(c.url(path)?).header("x-captain-auth", &token))
    };
    let path = "user/apps/appDefinitions";
    let defs: Definitions = c
        .call(get(path)?, path)
        .await?
        .and_then(|d| serde_json::from_value(d).ok())
        .ok_or_else(|| not_caprover(path))?;
    // Projects came in CapRover 1.14; older ones have no such route.
    let path = "user/projects";
    let projects = match c.call(get(path)?, path).await? {
        Some(d) => {
            serde_json::from_value::<Projects>(d)
                .map_err(|_| not_caprover(path))?
                .projects
        }
        None => Vec::new(),
    };
    Ok(Inventory {
        host,
        root_domain: defs.root_domain,
        apps: defs.app_definitions,
        projects,
    })
}

/// Where an App comes from.
enum From {
    Git { url: String, branch: String },
    Image(String),
    Database(&'static databases::Kind, String),
}

impl AppDef {
    /// The image of the deployed version, when there is one.
    fn image(&self) -> Option<&str> {
        self.versions
            .iter()
            .find(|v| v.version == self.deployed_version)
            .and_then(|v| v.deployed_image_name.as_deref())
            .map(str::trim)
            .filter(|i| !i.is_empty() && *i != PLACEHOLDER)
    }

    fn repo(&self) -> Option<&RepoInfo> {
        self.app_push_webhook
            .as_ref()?
            .repo_info
            .as_ref()
            .filter(|r| !r.repo.trim().is_empty())
    }

    fn source(&self) -> Result<From, String> {
        if let Some(r) = self.repo() {
            let branch = match r.branch.trim() {
                "" => "main",
                b => b,
            };
            return Ok(From::Git {
                url: git_url(&r.repo)?,
                branch: branch.into(),
            });
        }
        let image = self
            .image()
            .ok_or("It was never deployed in CapRover: nothing to start from.")?;
        if built_here(image) {
            return Err("CapRover built its image from an upload and keeps it in its own registry: connect a Git repository or push the image to a registry, then import again.".into());
        }
        apps::validate_image(image).map_err(|e| format!("Its image: {e}"))?;
        Ok(match database(image) {
            Some(kind) => From::Database(kind, image.into()),
            None => From::Image(image.into()),
        })
    }

    /// The Build drawer's base directory: where the captain-definition
    /// sits in the repository.
    fn build_dir(&self) -> String {
        let path = self.captain_definition_relative_file_path.trim();
        let dir = path.rsplit_once('/').map_or("", |(d, _)| d);
        match dir.trim_start_matches("./").trim_matches('/') {
            "." => String::new(),
            d => d.to_string(),
        }
    }
}

/// CapRover names the images it builds `img-captain-<app>:<version>`,
/// optionally under its registry.
fn built_here(image: &str) -> bool {
    image
        .rsplit('/')
        .next()
        .is_some_and(|last| last.starts_with("img-captain-"))
}

/// A one-click database, recognised by its official image.
fn database(image: &str) -> Option<&'static databases::Kind> {
    let repo = image.split('@').next().unwrap_or_default();
    let repo = match repo.rsplit_once(':') {
        Some((r, tag)) if !tag.contains('/') => r,
        _ => repo,
    };
    let repo = repo.strip_prefix("docker.io/").unwrap_or(repo);
    let repo = repo.strip_prefix("library/").unwrap_or(repo);
    databases::find(match repo {
        "postgres" => "postgres",
        "mysql" => "mysql",
        "mariadb" => "mariadb",
        "mongo" => "mongodb",
        "redis" => "redis",
        _ => return None,
    })
}

/// CapRover takes repositories as `github.com/owner/repo`, with or
/// without a scheme. A login typed into the URL is dropped.
fn git_url(repo: &str) -> Result<String, String> {
    let repo = repo.trim();
    if repo.starts_with("git@") || repo.starts_with("ssh://") {
        return Ok(repo.to_string());
    }
    let full = if repo.contains("://") {
        repo.to_string()
    } else {
        format!("https://{repo}")
    };
    let bad = || "Its Git repository is not an address Roolify clones.".to_string();
    let mut u = Url::parse(&full).map_err(|_| bad())?;
    if !matches!(u.scheme(), "http" | "https") || u.host_str().is_none() {
        return Err(bad());
    }
    let _ = u.set_username("");
    let _ = u.set_password(None);
    Ok(u.to_string().trim_end_matches('/').to_string())
}

/// The CapRover App a variable's URL points at, as `srv-captain--<app>`.
fn service_host(value: &str) -> Option<String> {
    let u = Url::parse(value.trim()).ok()?;
    u.host_str()?
        .strip_prefix(SERVICE_PREFIX)
        .map(str::to_string)
}

/// Turn what was read into items and skips. Slugs are the wanted ones;
/// the core settles them.
#[must_use]
pub fn plan(inv: Inventory) -> Plan {
    let projects: HashMap<&str, &str> = inv
        .projects
        .iter()
        .map(|p| (p.id.as_str(), p.name.as_str()))
        .collect();
    let place = |id: Option<&String>| match id.and_then(|id| projects.get(id.as_str())) {
        Some(name) => ((*name).to_string(), slugify(name, 32)),
        None => ("Default".to_string(), "default".to_string()),
    };
    let sources: Vec<(&AppDef, Result<From, String>)> =
        inv.apps.iter().map(|a| (a, a.source())).collect();
    let dbs: Vec<&str> = sources
        .iter()
        .filter(|(_, s)| matches!(s, Ok(From::Database(..))))
        .map(|(a, _)| a.app_name.as_str())
        .collect();

    let mut items = Vec::new();
    let mut skipped = Vec::new();
    for (a, source) in sources {
        let from = match source {
            Ok(f) => f,
            Err(reason) => {
                skipped.push(Skipped {
                    name: a.app_name.clone(),
                    reason,
                });
                continue;
            }
        };
        let (project_name, project) = place(a.project_id.as_ref());
        let slug = slugify(&a.app_name, 29);
        let mut notes = Vec::new();
        if let From::Database(kind, image) = from {
            notes.push("Starts empty with a new password: load the data with a dump import, then point Apps at it.".into());
            items.push(Item {
                key: a.app_name.clone(),
                name: a.app_name.clone(),
                project,
                environment: crate::models::environments::DEFAULT_NAME.into(),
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
                app: String::new(),
                joins: None,
                imported: None,
            });
            continue;
        }

        // Variables: a URL at a one-click database becomes a link to it;
        // other srv-captain-- names are kept and pointed out.
        let mut links = Vec::new();
        let mut internal = Vec::new();
        let mut vars = Vec::new();
        for v in &a.env_vars {
            match service_host(&v.value) {
                Some(db)
                    if dbs.contains(&db.as_str())
                        && crate::models::env_vars::validate_key(&v.key).is_ok() =>
                {
                    links.push((v.key.clone(), db));
                    continue;
                }
                _ => {}
            }
            if v.value.contains(SERVICE_PREFIX) {
                internal.push(v.key.clone());
            }
            vars.push(Var {
                key: v.key.clone(),
                value: Some(v.value.clone()),
                runtime: true,
            });
        }
        let (env, env_notes) = variables(vars);
        internal.retain(|k| env.iter().any(|(e, _)| e == k));

        let web = !a.not_expose_as_web_app;
        let mut domains: Vec<String> = Vec::new();
        if web {
            for d in &a.custom_domain {
                let d = d.public_domain.trim().to_ascii_lowercase();
                if !d.is_empty() && !domains.contains(&d) {
                    domains.push(d);
                }
            }
            if !inv.root_domain.is_empty() {
                notes.push(format!(
                    "Its address {}.{} stays with CapRover; Roolify gives it a new one.",
                    a.app_name, inv.root_domain
                ));
            }
        }
        let (what, mut form) = match &from {
            From::Git { url, branch } => {
                notes.push(format!(
                    "CapRover built it from {}; Roolify builds the Dockerfile in that directory, or with Railpack when there is none.",
                    a.captain_definition_relative_file_path
                ));
                let r = a.repo().map(|r| r.has_password || r.has_ssh_key);
                if r == Some(true) {
                    notes.push(
                        "CapRover's Git login stays behind: give Roolify access to the repository."
                            .into(),
                    );
                }
                (
                    format!("Git {url} ({branch})"),
                    apps::AppForm {
                        source: "git".into(),
                        git_url: url.clone(),
                        git_branch: branch.clone(),
                        ..Default::default()
                    },
                )
            }
            From::Image(image) => (
                format!("Image {image}"),
                apps::AppForm {
                    source: "image".into(),
                    image: image.clone(),
                    ..Default::default()
                },
            ),
            From::Database(..) => unreachable!(),
        };
        form.slug.clone_from(&slug);
        form.port = a.container_http_port.unwrap_or(80).to_string();
        if let Some((main, more)) = domains.split_first() {
            form.domain.clone_from(main);
            form.domains = more.join("\n");
        }
        if !web {
            form.role = "internal".into();
        }

        notes.extend(env_notes);
        if !internal.is_empty() {
            notes.push(format!(
                "{} use CapRover's {SERVICE_PREFIX} names: point them at the imported components.",
                internal.join(", ")
            ));
        }
        if a.instance_count != 1 {
            notes.push(format!(
                "CapRover ran {} instances; Roolify starts one.",
                a.instance_count
            ));
        }
        let paths: Vec<&str> = a
            .volumes
            .iter()
            .map(|v| v.container_path.trim())
            .filter(|p| !p.is_empty())
            .collect();
        if !paths.is_empty() {
            notes.push(format!(
                "Its data in {} stays behind: add volumes and copy the files.",
                paths.join(", ")
            ));
        } else if a.has_persistent_data {
            notes.push(
                "It kept persistent data in CapRover: add volumes and copy the files.".into(),
            );
        }
        let ports: Vec<String> = a
            .ports
            .iter()
            .filter_map(|p| Some(format!("{}:{}", p.host_port?, p.container_port?)))
            .collect();
        if !ports.is_empty() {
            notes.push(format!(
                "Host ports {} stay closed: Roolify routes HTTP through its proxy.",
                ports.join(", ")
            ));
        }
        let some = |s: &Option<String>| s.as_deref().is_some_and(|s| !s.trim().is_empty());
        if a.http_auth
            .as_ref()
            .is_some_and(|h| h["user"].as_str().is_some_and(|u| !u.is_empty()))
        {
            notes.push("Its HTTP basic auth stays behind.".into());
        }
        if some(&a.custom_nginx_config) {
            notes.push("Its custom nginx config stays behind.".into());
        }
        if some(&a.redirect_domain) {
            notes.push("Its redirect to one domain stays behind.".into());
        }
        if some(&a.pre_deploy_function) {
            notes.push("Its pre-deploy function stays behind.".into());
        }
        if some(&a.service_update_override) {
            notes.push("Its Swarm service override stays behind.".into());
        }

        items.push(Item {
            key: a.app_name.clone(),
            name: a.app_name.clone(),
            project,
            environment: crate::models::environments::DEFAULT_NAME.into(),
            slug,
            what,
            domains,
            vars: env.len() + links.len(),
            notes,
            make: Make::App {
                form: Box::new(form),
                build: match from {
                    From::Git { .. } => (a.build_dir(), String::new()),
                    _ => (String::new(), String::new()),
                },
                env,
                links,
            },
            project_name,
            app: String::new(),
            joins: None,
            imported: None,
        });
    }
    Plan {
        source: Source::CapRover,
        host: inv.host,
        items,
        skipped,
        plain_http: Vec::new(),
    }
}
