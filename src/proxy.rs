//! Caddy's whole config is rebuilt from the database and loaded in one call,
//! so the running proxy always matches what the panel shows.

use std::{
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::Duration,
};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use sea_orm::{ColumnTrait, ConnectionTrait, EntityTrait, QueryFilter};
use serde_json::{json, Value};

use crate::{
    listen::Listen,
    localhttp::{self, Target},
    models::{
        _entities::{apps, deployments},
        apps::Role,
    },
    settings::Settings,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Upstream {
    Unix(PathBuf),
    Dial(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub host: String,
    pub upstream: Upstream,
    pub tls: bool,
}

/// `blog.203-0-113-7.sslip.io`, or `203-0-113-7.sslip.io` for the panel.
#[must_use]
pub fn sslip_host(slug: Option<&str>, ip: Ipv4Addr) -> String {
    let ip = ip.to_string().replace('.', "-");
    slug.map_or_else(
        || format!("{ip}.sslip.io"),
        |s| format!("{s}.{ip}.sslip.io"),
    )
}

/// Where people reach an app: its domain over HTTPS, else its sslip.io
/// address over HTTP, else nowhere yet.
#[must_use]
pub fn app_url(app: &crate::models::_entities::apps::Model, s: &Settings) -> Option<String> {
    app.domain.as_ref().map_or_else(
        || {
            s.public_ip
                .map(|ip| format!("http://{}", sslip_host(Some(&app.slug), ip)))
        },
        |d| Some(format!("https://{d}")),
    )
}

fn dial(u: &Upstream) -> String {
    match u {
        Upstream::Unix(p) => format!("unix/{}", p.display()),
        Upstream::Dial(d) => d.clone(),
    }
}

#[must_use]
pub fn build_config(sites: &[Site], acme_email: Option<&str>, admin_socket: &Path) -> Value {
    let mut sites = sites.to_vec();
    sites.sort_by(|a, b| a.host.cmp(&b.host));
    let routes = |tls: bool| -> Vec<Value> {
        sites
            .iter()
            .filter(|s| s.tls == tls)
            .map(|s| {
                json!({
                    "match": [{"host": [s.host]}],
                    "handle": [{"handler": "reverse_proxy", "upstreams": [{"dial": dial(&s.upstream)}]}],
                    "terminal": true,
                })
            })
            .collect()
    };
    let skip: Vec<&str> = sites
        .iter()
        .filter(|s| !s.tls)
        .map(|s| s.host.as_str())
        .collect();
    // Port 80 serves the HTTP-only sslip hosts (Caddy adds redirects there
    // for the TLS hosts). Port 443 exists only when some host has TLS: a
    // plain-HTTP answer on 443 breaks browsers that try HTTPS first.
    let mut servers = json!({"http": {
        "listen": [":80"],
        "routes": routes(false),
        "automatic_https": {"skip": skip},
    }});
    let tls_routes = routes(true);
    if !tls_routes.is_empty() {
        servers["https"] = json!({"listen": [":443"], "routes": tls_routes});
    }
    let mut cfg = json!({
        "admin": {"listen": format!("unix/{}", admin_socket.display())},
        "apps": {"http": {"grace_period": "5s", "servers": servers}},
    });
    if let Some(email) = acme_email {
        cfg["apps"]["tls"] = json!({"automation": {"policies": [
            {"issuers": [{"module": "acme", "email": email}]}
        ]}});
    }
    cfg
}

#[async_trait]
pub trait Proxy: Send + Sync {
    async fn load(&self, config: &Value) -> Result<()>;
}

pub struct CaddyProxy {
    pub admin_socket: PathBuf,
}

#[async_trait]
impl Proxy for CaddyProxy {
    async fn load(&self, config: &Value) -> Result<()> {
        let (status, body) = localhttp::request(
            &Target::Unix(self.admin_socket.clone()),
            hyper::Method::POST,
            "/load",
            "localhost",
            Some(config.clone()),
            // Under SQLite's 5 s busy timeout: the deploy holds a write
            // transaction around this call.
            Duration::from_secs(4),
        )
        .await?;
        if status.is_success() {
            Ok(())
        } else {
            Err(Error::string(&format!(
                "caddy refused the config ({status}): {body}"
            )))
        }
    }
}

/// The sites Caddy should serve: the panel plus every app with a live deployment.
///
/// # Errors
/// Database failure.
pub async fn sites<C: ConnectionTrait>(db: &C, settings: &Settings) -> Result<Vec<Site>> {
    let mut sites = Vec::new();
    let panel = match &settings.listen {
        Listen::Unix(p) => Upstream::Unix(p.clone()),
        Listen::Tcp(a) => Upstream::Dial(a.to_string()),
    };
    if let Some(d) = &settings.panel_domain {
        sites.push(Site {
            host: d.clone(),
            upstream: panel.clone(),
            tls: true,
        });
    }
    if let Some(ip) = settings.public_ip {
        sites.push(Site {
            host: sslip_host(None, ip),
            upstream: panel,
            tls: false,
        });
    }
    let live = apps::Entity::find()
        .filter(apps::Column::CurrentDeploymentId.is_not_null())
        .find_also_related(deployments::Entity)
        .all(db)
        .await?;
    for (app, dep) in live.into_iter().filter(|(a, _)| {
        a.role() == Role::Public && (a.kind != "compose" || a.compose_service.is_some())
    }) {
        // find_also_related joins on app_id; keep only the current deployment.
        let Some(dep) = dep.filter(|d| Some(d.id) == app.current_deployment_id) else {
            continue;
        };
        let Some(container) = dep.container_name else {
            continue;
        };
        // A Compose service keeps its alias across `compose up`.
        let upstream = match &app.compose_service {
            Some(service) if app.kind == "compose" => {
                Upstream::Dial(format!("{}-{service}:{}", app.slug, app.port))
            }
            _ => Upstream::Dial(format!("{container}:{}", app.port)),
        };
        if let Some(ip) = settings.public_ip {
            sites.push(Site {
                host: sslip_host(Some(&app.slug), ip),
                upstream: upstream.clone(),
                tls: false,
            });
        }
        if let Some(d) = app.domain {
            sites.push(Site {
                host: d,
                upstream,
                tls: true,
            });
        }
    }
    Ok(sites)
}

/// Rebuild Caddy's config from the database and load it.
///
/// # Errors
/// Database failure or Caddy refusing the config.
pub async fn sync<C: ConnectionTrait>(
    db: &C,
    settings: &Settings,
    proxy: &dyn Proxy,
) -> Result<()> {
    let sites = sites(db, settings).await?;
    proxy
        .load(&build_config(
            &sites,
            settings.acme_email.as_deref(),
            Path::new(ADMIN_SOCKET),
        ))
        .await
}

/// Where Caddy's admin API listens, shared with the Caddy container.
pub const ADMIN_SOCKET: &str = "/run/roolify/caddy-admin.sock";
