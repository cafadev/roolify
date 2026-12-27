//! Caddy's whole config is rebuilt from the database and loaded in one call,
//! so the running proxy always matches what the panel shows.

use std::{
    collections::HashSet,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::Duration,
};

pub mod fallback;
pub mod handoff;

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
        servers,
    },
    secrets::SecretKey,
    settings::Settings,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Upstream {
    Unix(PathBuf),
    Dial(String),
    /// A permanent redirect to this origin, keeping path and query.
    Redirect(String),
    /// The other platform's proxy at `host:443`, over TLS with the
    /// request's own name: it serves its domains on HTTPS only, and over
    /// HTTP would redirect to HTTPS forever. Its certificate is not
    /// checked (it can no longer renew it), Caddy holds the real one.
    Fallback(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BasicAuth {
    pub user: String,
    /// bcrypt.
    pub hash: String,
}

/// An uploaded certificate chain and its key, both PEM.
#[derive(Clone, PartialEq, Eq)]
pub struct Cert {
    pub pem: String,
    pub key: String,
}

impl std::fmt::Debug for Cert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Cert { .. }")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Site {
    pub host: String,
    /// Path routing: only requests for this path and what is under it.
    pub path: Option<String>,
    pub upstream: Upstream,
    pub tls: bool,
    /// Asked before anything is proxied; a redirect never asks.
    pub auth: Option<BasicAuth>,
    /// Served for this host instead of one from Let's Encrypt.
    pub cert: Option<Cert>,
    /// Reached only through a Cloudflare Tunnel: served over HTTP on
    /// `TUNNEL_PORT`, which is not published, and never on 80 or 443.
    pub tunnel: bool,
}

/// The port inside the Caddy container that `cloudflared` sends requests to.
pub const TUNNEL_PORT: u16 = 8080;

/// `blog.203-0-113-7.sslip.io`, or `203-0-113-7.sslip.io` for the panel.
#[must_use]
pub fn sslip_host(slug: Option<&str>, ip: Ipv4Addr) -> String {
    let ip = ip.to_string().replace('.', "-");
    slug.map_or_else(
        || format!("{ip}.sslip.io"),
        |s| format!("{s}.{ip}.sslip.io"),
    )
}

/// The base domain of `server` (`None`: the panel host): its public
/// components answer on `<slug>.<base>`.
#[must_use]
pub fn base_domain<'a>(s: &'a Settings, server: Option<&'a servers::Model>) -> Option<&'a str> {
    match server {
        Some(server) => server.base_domain.as_deref(),
        // Typed into the environment, so checked here.
        None => s
            .base_domain
            .as_deref()
            .filter(|b| crate::models::apps::validate_domain(b).is_ok()),
    }
}

/// Where people reach an app on `server` (`None`: the panel host): its
/// domain over HTTPS, else its first other route with its path, else its
/// name under the server's base domain over HTTPS, else its sslip.io
/// address over HTTP, else nowhere yet.
#[must_use]
pub fn app_url(
    app: &crate::models::_entities::apps::Model,
    s: &Settings,
    server: Option<&servers::Model>,
) -> Option<String> {
    if let Some(d) = &app.domain {
        return Some(format!("https://{d}"));
    }
    if let Some(r) = crate::routing::extra_routes(app).into_iter().next() {
        return Some(format!("https://{}{}", r.host, r.path.unwrap_or_default()));
    }
    if let Some(base) = base_domain(s, server).filter(|_| app.tunnel_token.is_none()) {
        return Some(format!("https://{}.{base}", app.slug));
    }
    public_ip(s, server).map(|ip| format!("http://{}", sslip_host(Some(&app.slug), ip)))
}

fn handlers(s: &Site) -> Vec<Value> {
    let dial = match &s.upstream {
        Upstream::Unix(p) => format!("unix/{}", p.display()),
        Upstream::Dial(d) => d.clone(),
        // Caddy sets X-Forwarded-For/-Proto/-Host, but over a TLS transport
        // it sends the upstream's address as Host: set it back to the
        // visitor's so Coolify's Traefik matches its router.
        Upstream::Fallback(d) => {
            return vec![json!({
                "handler": "reverse_proxy",
                "upstreams": [{"dial": d}],
                "headers": {"request": {"set": {"Host": ["{http.request.host}"]}}},
                "transport": {"protocol": "http", "tls": {
                    "insecure_skip_verify": true,
                    "server_name": "{http.request.host}",
                }},
            })]
        }
        Upstream::Redirect(to) => {
            return vec![json!({
                "handler": "static_response",
                "status_code": 301,
                "headers": {"Location": [format!("{to}{{http.request.uri}}")]},
            })]
        }
    };
    let mut out = Vec::new();
    if let Some(a) = &s.auth {
        out.push(json!({
            "handler": "authentication",
            "providers": {"http_basic": {
                "accounts": [{"username": a.user, "password": a.hash}],
                "hash": {"algorithm": "bcrypt"},
            }},
        }));
    }
    out.push(json!({"handler": "reverse_proxy", "upstreams": [{"dial": dial}]}));
    out
}

#[must_use]
pub fn build_config(sites: &[Site], acme_email: Option<&str>, admin_socket: &Path) -> Value {
    let mut sites = sites.to_vec();
    // Caddy takes the first route that matches: on one host, the longest
    // path first and the host without a path last.
    let depth = |s: &Site| std::cmp::Reverse(s.path.as_ref().map_or(0, String::len));
    sites.sort_by(|a, b| (&a.host, depth(a), &a.path).cmp(&(&b.host, depth(b), &b.path)));
    let routes = |tls: bool, tunnel: bool| -> Vec<Value> {
        sites
            .iter()
            .filter(|s| s.tls == tls && s.tunnel == tunnel)
            .map(|s| {
                let mut m = json!({"host": [s.host]});
                if let Some(p) = &s.path {
                    m["path"] = json!([p, format!("{p}/*")]);
                }
                json!({
                    "match": [m],
                    "handle": handlers(s),
                    "terminal": true,
                })
            })
            .collect()
    };
    let skip: Vec<&str> = sites
        .iter()
        .filter(|s| !s.tls && !s.tunnel)
        .map(|s| s.host.as_str())
        .collect();
    // Port 80 serves the HTTP-only sslip hosts (Caddy adds redirects there
    // for the TLS hosts). Port 443 exists only when some host has TLS: a
    // plain-HTTP answer on 443 breaks browsers that try HTTPS first.
    let mut servers = json!({"http": {
        "listen": [":80"],
        "routes": routes(false, false),
        "automatic_https": {"skip": skip},
    }});
    let tls_routes = routes(true, false);
    if !tls_routes.is_empty() {
        servers["https"] = json!({"listen": [":443"], "routes": tls_routes});
    }
    // Cloudflare terminates TLS; nobody but `cloudflared` reaches this port.
    let tunnel_routes = routes(false, true);
    if !tunnel_routes.is_empty() {
        servers["tunnel"] = json!({
            "listen": [format!(":{TUNNEL_PORT}")],
            "routes": tunnel_routes,
            "automatic_https": {"disable": true},
        });
    }
    let mut cfg = json!({
        "admin": {"listen": format!("unix/{}", admin_socket.display())},
        "apps": {"http": {"grace_period": "5s", "servers": servers}},
    });
    let mut tls = serde_json::Map::new();
    if let Some(email) = acme_email {
        tls.insert(
            "automation".into(),
            json!({"policies": [{"issuers": [{"module": "acme", "email": email}]}]}),
        );
    }
    // Caddy obtains no certificate for a name a loaded one already covers.
    let certs: Vec<Value> = sites
        .iter()
        .filter_map(|s| s.cert.as_ref())
        .map(|c| json!({"certificate": c.pem, "key": c.key}))
        .collect();
    if !certs.is_empty() {
        tls.insert("certificates".into(), json!({"load_pem": certs}));
    }
    if !tls.is_empty() {
        cfg["apps"]["tls"] = Value::Object(tls);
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

/// The IPv4 address sslip.io hosts on `server` point at: the server's
/// host when it is one, the panel's public IP for the panel host.
#[must_use]
pub fn public_ip(settings: &Settings, server: Option<&servers::Model>) -> Option<Ipv4Addr> {
    match server {
        Some(s) => s.ipv4(),
        None => settings.public_ip,
    }
}

/// The host part of a URL that reaches a port published on `server`
/// (`None`: the panel host): its address, or its name when it was saved by
/// name.
#[must_use]
pub fn host_of(settings: &Settings, server: Option<&servers::Model>) -> Option<String> {
    match server {
        // An IPv6 address needs brackets before a port.
        Some(s) if s.host.contains(':') && !s.host.starts_with('[') => {
            Some(format!("[{}]", s.host))
        }
        Some(s) => Some(s.host.clone()),
        None => settings.public_ip.map(|ip| ip.to_string()),
    }
}

/// The sites one Caddy should serve: on the panel host (`server` None),
/// the panel, every App with no server and, after a handoff, the domains
/// the other platform's proxy still answers; on a server, its own Apps
/// and, after a handoff there, the domains its other proxy still answers.
/// Only components with a live deployment are routed.
///
/// # Errors
/// Database failure.
pub async fn sites<C: ConnectionTrait>(
    db: &C,
    settings: &Settings,
    server: Option<&servers::Model>,
) -> Result<Vec<Site>> {
    let mut sites = routed(db, settings, server).await?;
    let id = server.map(|s| s.id);
    let plain: HashSet<String> = fallback::plain_http(db, id).await?.into_iter().collect();
    // Something in front ends TLS and sends plain HTTP (a tunnel on the
    // host, a load balancer): a redirect to HTTPS would loop there, and
    // no certificate could be issued.
    for s in sites.iter_mut().filter(|s| plain.contains(&s.host)) {
        s.tls = false;
        s.cert = None;
    }
    let Some(h) = handoff::current(db, id).await? else {
        return Ok(sites);
    };
    let back: HashSet<String> = fallback::list(db, id)
        .await?
        .into_iter()
        .filter(|(_, by)| *by == fallback::ServedBy::Fallback)
        .map(|(d, _)| d)
        .collect();
    // Not cut over yet: the other proxy answers, even where an App
    // imported into Roolify already names the domain.
    sites.retain(|s| !back.contains(&s.host));
    sites.extend(back.into_iter().map(|host| {
        let tls = !plain.contains(&host);
        let upstream = if tls {
            Upstream::Fallback(format!("{}:443", h.fallback))
        } else {
            // Coolify has no HTTPS router for it, and no redirect either.
            Upstream::Dial(format!("{}:80", h.fallback))
        };
        Site {
            host,
            path: None,
            upstream,
            tls,
            auth: None,
            cert: None,
            tunnel: false,
        }
    }));
    Ok(sites)
}

/// The own sites of `server` (`None`: the panel host), without the other
/// proxy's domains.
///
/// # Errors
/// Database failure.
pub async fn own_sites<C: ConnectionTrait>(
    db: &C,
    settings: &Settings,
    server: Option<&servers::Model>,
) -> Result<Vec<Site>> {
    routed(db, settings, server).await
}

async fn routed<C: ConnectionTrait>(
    db: &C,
    settings: &Settings,
    server: Option<&servers::Model>,
) -> Result<Vec<Site>> {
    let mut sites = Vec::new();
    let panel = match &settings.listen {
        Listen::Unix(p) => Upstream::Unix(p.clone()),
        Listen::Tcp(a) => Upstream::Dial(a.to_string()),
    };
    let here = server.map(|s| s.id);
    let ip = public_ip(settings, server);
    let base = base_domain(settings, server);
    // Names under the base domain, added last: a typed one wins.
    let mut generated = Vec::new();
    if let Some(d) = settings.panel_domain.as_ref().filter(|_| here.is_none()) {
        sites.push(Site {
            host: d.clone(),
            upstream: panel.clone(),
            tls: true,
            tunnel: false,
            path: None,
            auth: None,
            cert: None,
        });
    }
    // Through an SSH tunnel to the side port while another platform's
    // proxy holds 80/443 (see `boot::SIDE_PORT`).
    if here.is_none() {
        sites.push(Site {
            host: "localhost".into(),
            upstream: panel.clone(),
            tls: false,
            tunnel: false,
            path: None,
            auth: None,
            cert: None,
        });
    }
    if let Some(ip) = settings.public_ip.filter(|_| here.is_none()) {
        sites.push(Site {
            host: sslip_host(None, ip),
            upstream: panel,
            tls: false,
            tunnel: false,
            path: None,
            auth: None,
            cert: None,
        });
    }
    // Loaded on the first uploaded certificate only.
    let mut key: Option<Result<SecretKey, crate::secrets::SecretError>> = None;
    let live = apps::Entity::find()
        .filter(apps::Column::CurrentDeploymentId.is_not_null())
        .find_also_related(deployments::Entity)
        .all(db)
        .await?;
    for (app, dep) in live.into_iter().filter(|(a, _)| {
        a.role() == Role::Public
            && (a.kind != "compose" || a.compose_service.is_some())
            && a.server_id == here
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
        let auth = app
            .basic_auth_user
            .clone()
            .zip(app.basic_auth_hash.clone())
            .map(|(user, hash)| BasicAuth { user, hash });
        // A tunnelled domain has no public route at all: going around
        // Cloudflare would skip its Access rules and firewall.
        // Only an Admin turning the tunnel off brings a public route back,
        // even when the domain is cleared.
        let tunnel = app.tunnel_token.is_some();
        // The tunnel ends at the panel host's Caddy (:8080), so a server's
        // Caddy never serves a tunnelled App.
        if tunnel && here.is_some() {
            continue;
        }
        if let (Some(ip), false) = (ip, tunnel) {
            sites.push(Site {
                host: sslip_host(Some(&app.slug), ip),
                upstream: upstream.clone(),
                tls: false,
                tunnel: false,
                path: None,
                auth: auth.clone(),
                cert: None,
            });
        }
        if let (Some(base), false) = (base, tunnel) {
            generated.push(Site {
                host: format!("{}.{base}", app.slug),
                upstream: upstream.clone(),
                tls: true,
                tunnel: false,
                path: None,
                auth: auth.clone(),
                cert: None,
            });
        }
        for r in crate::routing::extra_routes(&app) {
            sites.push(Site {
                host: r.host,
                path: r.path,
                upstream: upstream.clone(),
                tls: !tunnel,
                tunnel,
                auth: auth.clone(),
                cert: None,
            });
        }
        let Some(d) = app.domain.clone() else {
            continue;
        };
        if let Some(alias) = crate::routing::alias(&d, app.domain_redirect.as_deref()) {
            sites.push(Site {
                host: alias,
                upstream: Upstream::Redirect(format!("https://{d}")),
                tls: !tunnel,
                tunnel,
                path: None,
                auth: None,
                cert: None,
            });
        }
        let cert = match (&app.tls_cert, &app.tls_key) {
            (Some(pem), Some(sealed)) if !tunnel => {
                let key = key
                    .get_or_insert_with(|| SecretKey::load(&settings.data_dir.join("secret.key")));
                if let Some(key) = key.as_ref().ok().and_then(|k| k.open(sealed).ok()) {
                    Some(Cert {
                        pem: pem.clone(),
                        key,
                    })
                } else {
                    // One unreadable key must not take every route down:
                    // Caddy falls back to Let's Encrypt for this name.
                    tracing::warn!(app = %app.slug, "could not open the uploaded TLS key");
                    None
                }
            }
            _ => None,
        };
        sites.push(Site {
            host: d,
            upstream,
            tls: !tunnel,
            tunnel,
            path: None,
            auth,
            cert,
        });
    }
    let typed: HashSet<String> = sites.iter().map(|s| s.host.clone()).collect();
    sites.extend(generated.into_iter().filter(|s| !typed.contains(&s.host)));
    // Cloudflare sends every request for a tunnelled host down the tunnel:
    // a sibling's path on it is served there too, never on 80 or 443.
    let tunnelled: HashSet<String> = sites
        .iter()
        .filter(|s| s.tunnel)
        .map(|s| s.host.clone())
        .collect();
    for s in sites.iter_mut().filter(|s| tunnelled.contains(&s.host)) {
        s.tunnel = true;
        s.tls = false;
        s.cert = None;
    }
    Ok(sites)
}

/// Rebuild the config of the Caddy on `server` (`None`: the panel host's)
/// from the database and load it into `proxy`, that Caddy.
///
/// # Errors
/// Database failure or Caddy refusing the config.
pub async fn sync<C: ConnectionTrait>(
    db: &C,
    settings: &Settings,
    proxy: &dyn Proxy,
    server: Option<&servers::Model>,
) -> Result<()> {
    let sites = sites(db, settings, server).await?;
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
