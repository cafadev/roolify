//! Machines the panel deploys to over SSH. The panel host is not a row: an
//! App with no server runs there, as it always did.

use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ActiveValue::Unchanged, ColumnTrait, ConnectionTrait,
    DbErr, EntityTrait, QueryFilter, QueryOrder,
};

pub use super::_entities::servers::{ActiveModel, Column, Entity, Model};
use super::{
    _entities::{app_groups, apps, component_files},
    FieldError,
};
use crate::secrets::SecretKey;

impl sea_orm::ActiveModelBehavior for ActiveModel {}

/// What an Admin types to add a server.
#[derive(Debug, Clone)]
pub struct NewServer {
    pub name: String,
    pub host: String,
    pub port: i32,
    pub user: String,
}

/// A host name or address `ssh` takes as one argument and never as an
/// option: letters, digits, dots, dashes, colons (IPv6), not starting with
/// a dash.
fn host_ok(h: &str) -> bool {
    !h.is_empty()
        && h.len() <= 253
        && !h.starts_with('-')
        && h.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':'))
}

/// A POSIX user name: lowercase letter or `_` first, then letters, digits,
/// `_` or `-`.
fn user_ok(u: &str) -> bool {
    let mut chars = u.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '-'))
        && u.len() <= 32
}

impl NewServer {
    /// # Errors
    /// The field that is wrong, with a message safe to show.
    pub fn validate(&self) -> Result<(), FieldError> {
        let n = self.name.trim();
        if n.is_empty() || n.len() > 64 {
            return Err(FieldError("Name must be 1 to 64 characters."));
        }
        if !host_ok(&self.host) {
            return Err(FieldError(
                "Host must be a host name or IP address (letters, digits, dots, dashes).",
            ));
        }
        if !(1..=65535).contains(&self.port) {
            return Err(FieldError("Port must be between 1 and 65535."));
        }
        if !user_ok(&self.user) {
            return Err(FieldError(
                "User must be a Unix user name, such as root or deploy.",
            ));
        }
        Ok(())
    }
}

/// Save a server with its new key pair, the private half sealed.
///
/// # Errors
/// Database failure, such as a name already taken.
pub async fn create<C: ConnectionTrait>(
    db: &C,
    key: &SecretKey,
    s: &NewServer,
    private: &str,
    public: &str,
) -> Result<Model, DbErr> {
    ActiveModel {
        name: Set(s.name.trim().to_string()),
        host: Set(s.host.clone()),
        port: Set(s.port),
        user: Set(s.user.clone()),
        ssh_key: Set(key.seal(private)),
        ssh_key_pub: Set(public.trim().to_string()),
        status: Set("unknown".into()),
        ..Default::default()
    }
    .insert(db)
    .await
}

/// Every server, by name.
///
/// # Errors
/// Database failure.
pub async fn all<C: ConnectionTrait>(db: &C) -> Result<Vec<Model>, DbErr> {
    Entity::find().order_by_asc(Column::Name).all(db).await
}

/// What uses the server, by name: a server listed here cannot be deleted.
/// One place to add any other use.
///
/// # Errors
/// Database failure.
pub async fn users_of<C: ConnectionTrait>(db: &C, id: i64) -> Result<Vec<String>, DbErr> {
    let mut names: Vec<String> = apps::Entity::find()
        .filter(apps::Column::ServerId.eq(id))
        .order_by_asc(apps::Column::Slug)
        .all(db)
        .await?
        .into_iter()
        .map(|a| a.slug)
        .collect();
    names.extend(
        apps::Entity::find()
            .filter(apps::Column::BuildServerId.eq(id))
            .order_by_asc(apps::Column::Slug)
            .all(db)
            .await?
            .into_iter()
            .map(|a| format!("{} (builds there)", a.slug)),
    );
    Ok(names)
}

/// Record the outcome of a check: `ok`, or `error` with why.
///
/// # Errors
/// Database failure.
pub async fn record_check<C: ConnectionTrait>(
    db: &C,
    id: i64,
    outcome: Result<Option<String>, String>,
) -> Result<(), DbErr> {
    // `last_error` carries a note when the check passed.
    let (status, error) = match outcome {
        Ok(note) => ("ok", note),
        Err(e) => ("error", Some(e)),
    };
    ActiveModel {
        id: Unchanged(id),
        status: Set(status.into()),
        last_error: Set(error),
        checked_at: Set(Some(chrono::Utc::now().into())),
        ..Default::default()
    }
    .update(db)
    .await?;
    Ok(())
}

impl Model {
    /// The server's IPv4 address when its host is one: its sslip.io hosts
    /// use it.
    #[must_use]
    pub fn ipv4(&self) -> Option<std::net::Ipv4Addr> {
        self.host.parse().ok()
    }
}

/// `host` as typed, compared the way `ssh` resolves it: lowercase, no
/// brackets around an IPv6 address, no trailing dot.
fn normal_host(host: &str) -> String {
    let h = host.trim().to_ascii_lowercase();
    let h = h
        .strip_prefix('[')
        .and_then(|x| x.strip_suffix(']'))
        .unwrap_or(&h);
    h.strip_suffix('.').unwrap_or(h).to_string()
}

/// An IP address as the system resolver reads it: std's forms, plus IPv4
/// shorthand such as `127.1` (the last part fills the remaining bytes).
fn resolver_ip(h: &str) -> Option<std::net::IpAddr> {
    if let Ok(ip) = h.parse() {
        return Some(ip);
    }
    let parts: Vec<u32> = h
        .split('.')
        .map(|p| p.parse().ok())
        .collect::<Option<_>>()?;
    let (last, head) = parts.split_last()?;
    if head.len() > 3 || head.iter().any(|b| *b > 255) {
        return None;
    }
    let tail_bits = 8 * (4 - head.len());
    if u64::from(*last) >> tail_bits != 0 {
        return None;
    }
    let ip =
        head.iter().fold(0u64, |acc, b| (acc << 8) | u64::from(*b)) << tail_bits | u64::from(*last);
    let ip = u32::try_from(ip).ok()?;
    Some(std::net::Ipv4Addr::from(ip).into())
}

/// Why `host` cannot be added as a server: it is the panel's own machine
/// (its public IP, its domain, a loopback or unspecified address, or
/// `localhost`), or another server's host. Names are compared as typed,
/// not resolved: a DNS alias of the same machine is not caught.
///
/// # Errors
/// Database failure.
pub async fn host_refused<C: ConnectionTrait>(
    db: &C,
    settings: &crate::settings::Settings,
    host: &str,
) -> Result<Option<String>, DbErr> {
    let host = normal_host(host);
    let ip = resolver_ip(&host);
    let panel = host == "localhost"
        || ip.is_some_and(|ip| ip.is_loopback() || ip.is_unspecified())
        || settings
            .public_ip
            .is_some_and(|p| ip == Some(std::net::IpAddr::V4(p)))
        || settings
            .panel_domain
            .as_deref()
            .is_some_and(|d| normal_host(d) == host);
    if panel {
        return Ok(Some(
            "That is the panel host, which runs Apps without being added.".into(),
        ));
    }
    Ok(Entity::find()
        .all(db)
        .await?
        .into_iter()
        .find(|s| normal_host(&s.host) == host)
        .map(|s| {
            format!(
                "That machine is already added as {}. Two servers on one address would clash on published ports.",
                s.name
            )
        }))
}

/// The server a service form or a create call means by `typed`, for a new
/// service of App `group_id`: an id, empty or 0 for the panel host, and
/// when it says nothing, where the App's newest service runs. The inner
/// `Err` is a refusal to show.
///
/// # Errors
/// Database failure.
pub async fn pick<C: ConnectionTrait>(
    db: &C,
    typed: Option<&str>,
    group_id: i64,
) -> Result<Result<Option<i64>, String>, DbErr> {
    let Some(typed) = typed else {
        return Ok(Ok(apps::Entity::find()
            .filter(apps::Column::GroupId.eq(group_id))
            .order_by_desc(apps::Column::Id)
            .one(db)
            .await?
            .and_then(|a| a.server_id)));
    };
    if matches!(typed.trim(), "" | "0") {
        return Ok(Ok(None));
    }
    let found = match typed.trim().parse::<i64>() {
        Ok(id) => Entity::find_by_id(id).one(db).await?,
        Err(_) => None,
    };
    Ok(found
        .map(|s| Some(s.id))
        .ok_or_else(|| NOT_LISTED.to_string()))
}

const NOT_LISTED: &str = "Pick a server from the list.";

/// The servers a service form offers, with the one [`pick`] would take
/// marked. Empty while the panel host is the only one.
///
/// # Errors
/// Database failure.
pub async fn choices<C: ConnectionTrait>(
    db: &C,
    typed: Option<&str>,
    group_id: Option<i64>,
) -> Result<Vec<serde_json::Value>, DbErr> {
    let selected = pick(db, typed, group_id.unwrap_or_default())
        .await?
        .ok()
        .flatten();
    Ok(all(db)
        .await?
        .into_iter()
        .map(|s| {
            serde_json::json!({
                "id": s.id, "name": s.name, "host": s.host, "selected": Some(s.id) == selected,
            })
        })
        .collect())
}

/// Put component `c` on `server` (`None`: the panel host), and with it the
/// components that run its image, or say why not: a preview follows its
/// App, a deployed component stays where it runs (moving it would leave its
/// container and data behind), and a server takes no Compose component or
/// config file.
///
/// # Errors
/// Database failure. The outer `Ok(Err(why))` is a refusal to show.
pub async fn place<C: ConnectionTrait>(
    db: &C,
    c: &apps::Model,
    server: Option<i64>,
) -> Result<Result<(), String>, DbErr> {
    if c.server_id == server {
        return Ok(Ok(()));
    }
    if let Some(id) = server {
        if Entity::find_by_id(id).one(db).await?.is_none() {
            return Ok(Err(NOT_LISTED.into()));
        }
    }
    let group = match c.group_id {
        Some(g) => app_groups::Entity::find_by_id(g).one(db).await?,
        None => None,
    };
    if group.is_some_and(|g| g.preview_of.is_some()) {
        return Ok(Err("A preview runs where its App does.".into()));
    }
    if c.image_from.is_some() {
        return Ok(Err(
            "It runs another service's image, which stays on that service's server. Move that one instead.".into(),
        ));
    }
    let mut moving = apps::Entity::find()
        .filter(apps::Column::ImageFrom.eq(c.id))
        .all(db)
        .await?;
    moving.insert(0, c.clone());
    // Its port belongs to the server it was opened on.
    if moving.iter().any(|c| c.public_port.is_some()) {
        return Ok(Err(
            "Close its public port before moving it to another server.".into(),
        ));
    }
    let live: Vec<&str> = moving
        .iter()
        .filter(|c| c.current_deployment_id.is_some())
        .map(|c| c.name.as_deref().unwrap_or(&c.slug))
        .collect();
    if !live.is_empty() {
        return Ok(Err(format!(
            "A service moves only before its first deploy: {} already deployed.",
            live.join(", ")
        )));
    }
    let ids: Vec<i64> = moving.iter().map(|c| c.id).collect();
    if server.is_some() {
        // `cloudflared` and Caddy's tunnel port run on the panel host.
        if moving.iter().any(|c| c.tunnel_token.is_some()) {
            return Ok(Err(
                "Cloudflare tunnels run on the panel host only; turn the tunnel off first.".into(),
            ));
        }
        if c.kind == "compose" {
            return Ok(Err(crate::deploy::REMOTE_COMPOSE.into()));
        }
        if component_files::Entity::find()
            .filter(component_files::Column::AppId.is_in(ids.clone()))
            .one(db)
            .await?
            .is_some()
        {
            return Ok(Err(crate::deploy::REMOTE_FILES.into()));
        }
    }
    apps::Entity::update_many()
        .col_expr(
            apps::Column::ServerId,
            sea_orm::sea_query::Expr::value(server),
        )
        .filter(apps::Column::Id.is_in(ids))
        .exec(db)
        .await?;
    Ok(Ok(()))
}
