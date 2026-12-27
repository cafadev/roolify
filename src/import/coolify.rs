//! Import from Coolify: read its API v4 once, with a token the Admin
//! pastes and nobody stores, and turn its applications and databases into
//! a [`Plan`].

use std::{collections::HashMap, time::Duration};

use reqwest::Url;
use serde::{de::DeserializeOwned, Deserialize};

use super::{slugify, variables, Item, Make, Plan, Skipped, Source, Var};
use crate::models::{apps, databases};

/// Largest answer read from Coolify, per request.
const MAX_BODY: usize = 16 << 20;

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

/// A client for `base` with `token`, used for these requests only.
fn client(base: Url, token: &str) -> Result<Coolify, String> {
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
    Ok(Coolify {
        http,
        base,
        token: token.to_string(),
    })
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ScheduledBackup {
    enabled: bool,
    frequency: String,
}

/// Every enabled scheduled backup of Coolify's databases, read with
/// `token` once.
///
/// # Errors
/// What went wrong, in words for the form.
pub async fn backups(
    base: Url,
    token: &str,
) -> Result<Vec<crate::leftovers::CoolifyBackup>, String> {
    let c = client(base, token)?;
    let mut out = Vec::new();
    for d in c.get::<Vec<Database>>("databases").await? {
        let list: Vec<ScheduledBackup> = c
            .get(&format!("databases/{}/backups", segment(&d.uuid)?))
            .await?;
        out.extend(list.into_iter().filter(|b| b.enabled).map(|b| {
            crate::leftovers::CoolifyBackup {
                database: d.uuid.clone(),
                name: d.name.clone(),
                frequency: b.frequency,
            }
        }));
    }
    Ok(out)
}

/// Read Coolify's projects, environments, applications (with their
/// variables) and databases with `token`, used for these requests only.
///
/// # Errors
/// What went wrong, in words for the form.
pub async fn read(base: Url, token: &str) -> Result<Inventory, String> {
    let c = client(base, token)?;
    let host = c.base.host_str().unwrap_or_default().to_string();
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

/// Whether an sslip.io or nip.io name resolves to `ip`, dotted
/// (`a.1.2.3.4.sslip.io`) or dashed (`a-1-2-3-4.sslip.io`).
fn points_at(host: &str, ip: std::net::Ipv4Addr) -> bool {
    let dotted = ip.to_string();
    let dashed = dotted.replace('.', "-");
    ["sslip.io", "nip.io"].iter().any(|zone| {
        [&dotted, &dashed].iter().any(|a| {
            let name = format!("{a}.{zone}");
            host == name
                || host.ends_with(&format!(".{name}"))
                || host.ends_with(&format!("-{name}"))
        })
    })
}

/// What [`routes`] reads from an App's `fqdn`.
struct Routes {
    /// `host` or `host/path`, in Coolify's order.
    routes: Vec<String>,
    /// The hosts Coolify serves on `http://` only.
    plain: Vec<String>,
    /// A generated sslip.io or nip.io name was left out.
    dropped: bool,
}

/// Coolify's comma-separated URLs as Roolify routes: `host` or
/// `host/path`. Its generated sslip.io and nip.io names are dropped
/// (Roolify gives every App its own) unless they resolve to `here`, the
/// server Coolify and Roolify share: Coolify really serves those there.
fn routes(fqdn: &str, here: Option<std::net::Ipv4Addr>) -> Routes {
    let mut out = Vec::new();
    let mut dropped = false;
    let (mut http, mut https) = (Vec::new(), Vec::new());
    for raw in fqdn.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let Some(u) = Url::parse(raw).ok().filter(|u| u.host_str().is_some()) else {
            continue;
        };
        let host = u.host_str().unwrap_or_default().to_ascii_lowercase();
        if (host.ends_with(".sslip.io") || host.ends_with(".nip.io"))
            && !here.is_some_and(|ip| points_at(&host, ip))
        {
            dropped = true;
            continue;
        }
        let seen = if u.scheme() == "http" {
            &mut http
        } else {
            &mut https
        };
        seen.push(host.clone());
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
    http.retain(|h| !https.contains(h));
    http.dedup();
    Routes {
        routes: out,
        plain: http,
        dropped,
    }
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

/// Turn what was read into items and skips.
#[must_use]
pub fn plan(inv: Inventory) -> Plan {
    plan_on(inv, None)
}

/// [`plan`] for an import onto the server at `here`, the one Coolify runs
/// on: its sslip.io names for `here` stay with their Apps.
#[must_use]
pub fn plan_on(inv: Inventory, here: Option<std::net::Ipv4Addr>) -> Plan {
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
    let mut plain_http = Vec::new();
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
        let slug = slugify(&a.name, 29);
        let mut notes = Vec::new();
        let Routes {
            routes: domains,
            plain,
            dropped,
        } = routes(a.fqdn.as_deref().unwrap_or_default(), here);
        plain_http.extend(plain);
        if dropped {
            notes.push("Its sslip.io address stays behind; Roolify gives it a new one.".into());
        }
        let (env, env_notes) = coolify_variables(envs);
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
                links: Vec::new(),
            },
            project_name,
            app: String::new(),
            joins: None,
            imported: None,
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
        let slug = slugify(&d.name, 29);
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
            app: String::new(),
            joins: None,
            imported: None,
        });
    }
    Plan {
        source: Source::Coolify,
        host: inv.host,
        items,
        skipped,
        plain_http,
    }
}

/// Coolify's variables as [`variables`] takes them: preview ones left
/// out, and the ones whose value the token could not read named apart.
fn coolify_variables(envs: Vec<EnvVar>) -> (Vec<(String, String)>, Vec<String>) {
    let mut hidden = Vec::new();
    let mut vars = Vec::new();
    for v in envs.into_iter().filter(|v| !v.is_preview) {
        // real_value resolves Coolify's {{project.X}} references.
        match v.real_value.or(v.value) {
            Some(value) => vars.push(Var {
                key: v.key,
                value: Some(value),
                runtime: v.is_runtime != Some(false),
            }),
            None => hidden.push(v.key),
        }
    }
    let (env, mut notes) = variables(vars);
    if !hidden.is_empty() {
        notes.insert(
            0,
            format!(
                "Coolify hid the value of {}: use a token with read:sensitive, or set them after.",
                hidden.join(", ")
            ),
        );
    }
    (env, notes)
}

#[cfg(test)]
mod tests {
    use super::{routes, segment};

    #[test]
    fn sslip_names_for_this_server_stay() {
        let fqdn = "https://whoami.143.198.20.37.sslip.io,http://a-10-0-0-9.nip.io,https://shop.example.com";
        let here = Some("143.198.20.37".parse().unwrap());
        let r = routes(fqdn, here);
        assert_eq!(
            r.routes,
            ["whoami.143.198.20.37.sslip.io", "shop.example.com"]
        );
        assert!(r.dropped);
        // Another address, or none known: dropped as before.
        assert_eq!(routes(fqdn, None).routes, ["shop.example.com"]);
        let other = Some("143.198.20.3".parse().unwrap());
        assert_eq!(routes(fqdn, other).routes, ["shop.example.com"]);
    }

    #[test]
    fn an_http_url_is_a_plain_http_host() {
        let fqdn = "http://old.example.com/api,https://shop.example.com,http://both.example.com,https://both.example.com/x";
        let r = routes(fqdn, None);
        assert_eq!(
            r.routes,
            [
                "old.example.com/api",
                "shop.example.com",
                "both.example.com",
                "both.example.com/x"
            ]
        );
        // A host Coolify also serves on HTTPS is not plain.
        assert_eq!(r.plain, ["old.example.com"]);
    }

    #[test]
    fn a_coolify_id_is_one_safe_path_segment() {
        assert_eq!(segment("a0store-01_x").unwrap(), "a0store-01_x");
        assert_eq!(segment("a/b?c#d").unwrap(), "a%2Fb%3Fc%23d");
        // Dots are encoded, so `..x` cannot climb; dots alone are refused.
        assert_eq!(segment("..x").unwrap(), "%2E%2Ex");
        assert!(segment("..").is_err());
        assert!(segment(".").is_err());
        assert!(segment("").is_err());
    }
}
