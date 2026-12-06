//! Tell the admin about deploys, alerts, failed backups and failed job runs
//! through email, a webhook, Discord, Telegram, Slack, Teams, Pushover, ntfy
//! or Gotify. Delivery never fails the caller: each channel gets 10 s, and an
//! error is stored on the channel.

use std::time::Duration;

use async_trait::async_trait;
use loco_rs::{app::AppContext, Error, Result};
use sea_orm::{ActiveModelTrait, ActiveValue::Set, DatabaseConnection, EntityTrait, QueryOrder};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{models::_entities::notify_channels, models::FieldError, secrets::SecretKey};

pub const TIMEOUT: Duration = Duration::from_secs(10);
const DISCORD_MAX: usize = 2000;
const PUSHOVER_MAX: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tls {
    /// Plain connection upgraded with STARTTLS, usually port 587.
    Starttls,
    /// TLS from the first byte, usually port 465.
    Tls,
    /// No encryption, for a relay on a private network.
    None,
}

/// Where a channel sends. Stored sealed: URLs and tokens are secrets.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ChannelConfig {
    Webhook {
        url: String,
    },
    Slack {
        url: String,
    },
    Discord {
        url: String,
    },
    Telegram {
        token: String,
        chat_id: String,
    },
    Teams {
        url: String,
    },
    Pushover {
        token: String,
        user: String,
    },
    Ntfy {
        /// Ends with `/`.
        server: String,
        topic: String,
        /// Empty for a topic without access control.
        token: String,
    },
    Gotify {
        /// Ends with `/`.
        server: String,
        token: String,
    },
    Email {
        host: String,
        port: u16,
        tls: Tls,
        username: String,
        password: String,
        from: String,
        to: String,
    },
}

/// Only the kind: every other field may be a secret.
impl std::fmt::Debug for ChannelConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ChannelConfig({})", self.kind())
    }
}

impl ChannelConfig {
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::Webhook { .. } => "webhook",
            Self::Slack { .. } => "slack",
            Self::Discord { .. } => "discord",
            Self::Telegram { .. } => "telegram",
            Self::Teams { .. } => "teams",
            Self::Pushover { .. } => "pushover",
            Self::Ntfy { .. } => "ntfy",
            Self::Gotify { .. } => "gotify",
            Self::Email { .. } => "email",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Event {
    DeploySucceeded,
    DeployFailed,
    AlertOpened,
    AlertResolved,
    BackupFailed,
    /// A job run on its own (scheduled or started from the panel) failed.
    JobFailed,
    Test,
    MemberInvited,
}

impl Event {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::DeploySucceeded => "deploy.succeeded",
            Self::DeployFailed => "deploy.failed",
            Self::AlertOpened => "alert.opened",
            Self::AlertResolved => "alert.resolved",
            Self::BackupFailed => "backup.failed",
            Self::JobFailed => "job.failed",
            Self::Test => "test",
            Self::MemberInvited => "member.invited",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Message {
    pub event: Event,
    pub title: String,
    pub text: String,
    /// A panel page about it, when the panel has an address.
    pub url: Option<String>,
}

impl Message {
    fn lines(&self) -> String {
        let mut s = format!("{}\n{}", self.title, self.text);
        if let Some(u) = &self.url {
            s.push('\n');
            s.push_str(u);
        }
        s
    }
}

/// The URL and JSON body for a chat or webhook channel; `None` for email.
#[must_use]
pub fn http_request(c: &ChannelConfig, m: &Message) -> Option<(String, serde_json::Value)> {
    match c {
        ChannelConfig::Webhook { url } => Some((
            url.clone(),
            json!({"event": m.event.as_str(), "title": m.title, "text": m.text, "url": m.url}),
        )),
        ChannelConfig::Slack { url } => Some((url.clone(), json!({"text": m.lines()}))),
        ChannelConfig::Discord { url } => {
            let text: String = m.lines().chars().take(DISCORD_MAX).collect();
            Some((url.clone(), json!({"content": text})))
        }
        ChannelConfig::Telegram { token, chat_id } => Some((
            format!("https://api.telegram.org/bot{token}/sendMessage"),
            json!({"chat_id": chat_id, "text": m.lines(), "disable_web_page_preview": true}),
        )),
        ChannelConfig::Teams { url } => {
            let actions: Vec<_> = m
                .url
                .iter()
                .map(|u| json!({"type": "Action.OpenUrl", "title": "Open in Roolify", "url": u}))
                .collect();
            let card = json!({
                "$schema": "http://adaptivecards.io/schemas/adaptive-card.json",
                "type": "AdaptiveCard",
                "version": "1.4",
                "body": [
                    {"type": "TextBlock", "text": m.title, "weight": "Bolder", "wrap": true},
                    {"type": "TextBlock", "text": m.text, "wrap": true},
                ],
                "actions": actions,
            });
            Some((
                url.clone(),
                json!({"type": "message", "attachments": [
                    {"contentType": "application/vnd.microsoft.card.adaptive", "content": card}
                ]}),
            ))
        }
        ChannelConfig::Pushover { token, user } => {
            let mut body = json!({
                "token": token,
                "user": user,
                "title": m.title,
                "message": m.text.chars().take(PUSHOVER_MAX).collect::<String>(),
            });
            if let Some(u) = &m.url {
                body["url"] = json!(u);
            }
            Some(("https://api.pushover.net/1/messages.json".into(), body))
        }
        ChannelConfig::Ntfy { server, topic, .. } => {
            let mut body = json!({"topic": topic, "title": m.title, "message": m.text});
            if let Some(u) = &m.url {
                body["click"] = json!(u);
            }
            Some((server.clone(), body))
        }
        ChannelConfig::Gotify { server, .. } => {
            let mut text = m.text.clone();
            if let Some(u) = &m.url {
                text.push('\n');
                text.push_str(u);
            }
            Some((
                format!("{server}message"),
                json!({"title": m.title, "message": text, "priority": 5}),
            ))
        }
        ChannelConfig::Email { .. } => None,
    }
}

/// The header that carries a channel's token, so it stays out of the URL.
/// Always `Authorization`: the HTTP client drops it on a redirect to another
/// host, where a custom header such as `X-Gotify-Key` would follow.
#[must_use]
pub fn auth_header(c: &ChannelConfig) -> Option<(&'static str, String)> {
    match c {
        ChannelConfig::Ntfy { token, .. } | ChannelConfig::Gotify { token, .. }
            if !token.is_empty() =>
        {
            Some(("authorization", format!("Bearer {token}")))
        }
        _ => None,
    }
}

#[async_trait]
pub trait Notifier: Send + Sync {
    /// # Errors
    /// When the channel refuses the message. The text must not hold secrets.
    async fn deliver(&self, c: &ChannelConfig, m: &Message) -> Result<()>;
}

/// Sends for real: HTTP for chats and webhooks, SMTP for email.
#[derive(Default)]
pub struct LiveNotifier;

#[async_trait]
impl Notifier for LiveNotifier {
    async fn deliver(&self, c: &ChannelConfig, m: &Message) -> Result<()> {
        if let Some((url, body)) = http_request(c, m) {
            // reqwest errors carry the URL, which may hold a token.
            let mut req = crate::http::client()?
                .post(url)
                .timeout(TIMEOUT)
                .header("content-type", "application/json")
                .body(body.to_string());
            if let Some((name, value)) = auth_header(c) {
                req = req.header(name, value);
            }
            let res = req
                .send()
                .await
                .map_err(|e| Error::string(&e.without_url().to_string()))?;
            if !res.status().is_success() {
                return Err(Error::string(&format!("HTTP {}", res.status().as_u16())));
            }
            return Ok(());
        }
        if let ChannelConfig::Email {
            host,
            port,
            tls,
            username,
            password,
            from,
            to,
        } = c
        {
            email(host, *port, *tls, username, password, from, to, m).await?;
        }
        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
async fn email(
    host: &str,
    port: u16,
    tls: Tls,
    username: &str,
    password: &str,
    from: &str,
    to: &str,
    m: &Message,
) -> Result<()> {
    use lettre::{
        transport::smtp::authentication::Credentials, AsyncSmtpTransport, AsyncTransport,
        Tokio1Executor,
    };
    let err = |e: &dyn std::fmt::Display| Error::string(&e.to_string());
    let msg = lettre::Message::builder()
        .from(from.parse().map_err(|e| err(&e))?)
        .to(to.parse().map_err(|e| err(&e))?)
        .subject(&m.title)
        .body(m.lines())
        .map_err(|e| err(&e))?;
    let builder = match tls {
        Tls::Starttls => AsyncSmtpTransport::<Tokio1Executor>::starttls_relay(host),
        Tls::Tls => AsyncSmtpTransport::<Tokio1Executor>::relay(host),
        Tls::None => Ok(AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(
            host,
        )),
    }
    .map_err(|e| err(&e))?
    .port(port)
    .timeout(Some(TIMEOUT));
    let builder = if username.is_empty() {
        builder
    } else {
        builder.credentials(Credentials::new(username.into(), password.into()))
    };
    builder.build().send(msg).await.map_err(|e| err(&e))?;
    Ok(())
}

/// # Errors
/// Database failure.
pub async fn create(
    db: &DatabaseConnection,
    key: &SecretKey,
    name: &str,
    config: &ChannelConfig,
    deploy_success: bool,
) -> Result<notify_channels::Model> {
    let sealed =
        key.seal(&serde_json::to_string(config).map_err(|e| Error::string(&e.to_string()))?);
    Ok(notify_channels::ActiveModel {
        kind: Set(config.kind().into()),
        name: Set(name.into()),
        config_sealed: Set(sealed),
        deploy_success: Set(deploy_success),
        ..Default::default()
    }
    .insert(db)
    .await?)
}

/// # Errors
/// Database failure.
pub async fn list(db: &DatabaseConnection) -> Result<Vec<notify_channels::Model>> {
    Ok(notify_channels::Entity::find()
        .order_by_asc(notify_channels::Column::Id)
        .all(db)
        .await?)
}

/// Deliver to one channel and record the outcome on it. Returns the error
/// text when it failed.
///
/// # Errors
/// Database failure only.
pub async fn send_one(
    db: &DatabaseConnection,
    key: &SecretKey,
    notifier: &dyn Notifier,
    channel: &notify_channels::Model,
    m: &Message,
    within: Duration,
) -> Result<Option<String>> {
    let config: Option<ChannelConfig> = key
        .open(&channel.config_sealed)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok());
    let outcome = match config {
        None => Err("the stored settings cannot be read".to_string()),
        Some(c) => match tokio::time::timeout(within, notifier.deliver(&c, m)).await {
            Err(_) => Err("timed out".to_string()),
            Ok(Err(e)) => Err(e.to_string()),
            Ok(Ok(())) => Ok(()),
        },
    };
    let mut row: notify_channels::ActiveModel = channel.clone().into();
    let error = outcome.err();
    if error.is_none() {
        row.last_sent_at = Set(Some(chrono::Utc::now().into()));
    }
    row.last_error = Set(error.clone());
    row.update(db).await?;
    Ok(error)
}

/// Send `m` to every channel that takes its event, all at once.
///
/// # Errors
/// Database failure only; a channel's failure is stored on it.
pub async fn send(
    db: &DatabaseConnection,
    key: &SecretKey,
    notifier: &dyn Notifier,
    m: &Message,
) -> Result<()> {
    send_within(db, key, notifier, m, TIMEOUT).await
}

/// [`send`] with a chosen per-channel limit.
///
/// # Errors
/// Database failure only.
pub async fn send_within(
    db: &DatabaseConnection,
    key: &SecretKey,
    notifier: &dyn Notifier,
    m: &Message,
    within: Duration,
) -> Result<()> {
    let channels: Vec<_> = list(db)
        .await?
        .into_iter()
        .filter(|c| m.event != Event::DeploySucceeded || c.deploy_success)
        .collect();
    let sends = channels
        .iter()
        .map(|c| send_one(db, key, notifier, c, m, within));
    for r in futures_util::future::join_all(sends).await {
        r?;
    }
    Ok(())
}

/// Send from anywhere with an `AppContext`; failures only reach the log.
pub async fn notify(ctx: &AppContext, m: Message) {
    let (Some(key), Some(notifier)) = (
        ctx.shared_store.get::<SecretKey>(),
        ctx.shared_store.get::<std::sync::Arc<dyn Notifier>>(),
    ) else {
        tracing::warn!("notifier missing from the shared store");
        return;
    };
    if let Err(e) = send(&ctx.db, &key, notifier.as_ref(), &m).await {
        tracing::warn!(error = %e, "could not record a notification");
    }
}

/// Email one person through the first email channel's SMTP server.
/// `Ok(false)` when no email channel is set up.
///
/// # Errors
/// The channel cannot be read, or the server refuses the message.
pub async fn email_to(ctx: &AppContext, to: &str, m: &Message) -> Result<bool> {
    let (Some(key), Some(notifier)) = (
        ctx.shared_store.get::<SecretKey>(),
        ctx.shared_store.get::<std::sync::Arc<dyn Notifier>>(),
    ) else {
        return Err(Error::string("notifier missing from the shared store"));
    };
    let Some(channel) = list(&ctx.db).await?.into_iter().find(|c| c.kind == "email") else {
        return Ok(false);
    };
    let config: ChannelConfig = key
        .open(&channel.config_sealed)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .ok_or_else(|| Error::string("the stored email settings cannot be read"))?;
    let ChannelConfig::Email {
        host,
        port,
        tls,
        username,
        password,
        from,
        ..
    } = config
    else {
        return Ok(false);
    };
    let config = ChannelConfig::Email {
        host,
        port,
        tls,
        username,
        password,
        from,
        to: to.to_string(),
    };
    tokio::time::timeout(TIMEOUT, notifier.deliver(&config, m))
        .await
        .map_err(|_| Error::string("timed out"))??;
    Ok(true)
}

/// The panel's own address, for links in messages.
#[must_use]
pub fn panel_url(s: &crate::settings::Settings) -> Option<String> {
    s.panel_domain.as_ref().map_or_else(
        || {
            s.public_ip
                .map(|ip| format!("http://{}", crate::proxy::sslip_host(None, ip)))
        },
        |d| Some(format!("https://{d}")),
    )
}

/// The add-channel form; every kind's fields arrive, only one kind's count.
/// No `Debug`: it carries tokens and passwords.
#[derive(Default, Deserialize)]
#[serde(default)]
pub struct ChannelForm {
    pub kind: String,
    pub name: String,
    pub url: String,
    pub token: String,
    pub chat_id: String,
    pub host: String,
    pub port: String,
    pub tls: String,
    pub username: String,
    pub password: String,
    pub from: String,
    pub to: String,
    pub server: String,
    pub topic: String,
    pub app_token: String,
    pub user_key: String,
    pub access_token: String,
    pub deploy_success: Option<String>,
}

pub(crate) fn web_url(raw: &str, allow_http: bool) -> Result<String, FieldError> {
    let u = reqwest::Url::parse(raw.trim()).map_err(|_| FieldError("Enter a full URL."))?;
    match u.scheme() {
        "https" => Ok(u.to_string()),
        "http" if allow_http => Ok(u.to_string()),
        _ if allow_http => Err(FieldError("The URL must start with https:// or http://.")),
        _ => Err(FieldError("The URL must start with https://.")),
    }
}

/// A self-hosted push server, `http` allowed, always ending with `/` so
/// paths join onto it.
fn server_url(raw: &str) -> Result<String, FieldError> {
    let mut u =
        reqwest::Url::parse(&web_url(raw, true)?).map_err(|_| FieldError("Enter a full URL."))?;
    if u.query().is_some() || u.fragment().is_some() {
        return Err(FieldError("Enter the server address without ? or #."));
    }
    if !u.path().ends_with('/') {
        u.set_path(&format!("{}/", u.path()));
    }
    Ok(u.to_string())
}

impl ChannelForm {
    /// # Errors
    /// The first field that does not fit the chosen kind.
    pub fn parse(&self) -> Result<(String, ChannelConfig), FieldError> {
        let name = self.name.trim();
        if name.is_empty() {
            return Err(FieldError("Give the channel a name."));
        }
        let config = match self.kind.as_str() {
            "webhook" => ChannelConfig::Webhook {
                url: web_url(&self.url, true)?,
            },
            "slack" => ChannelConfig::Slack {
                url: web_url(&self.url, false)?,
            },
            "discord" => ChannelConfig::Discord {
                url: web_url(&self.url, false)?,
            },
            "teams" => ChannelConfig::Teams {
                url: web_url(&self.url, false)?,
            },
            "pushover" => {
                let key = |s: &str| s.len() == 30 && s.chars().all(|c| c.is_ascii_alphanumeric());
                let (token, user) = (self.app_token.trim(), self.user_key.trim());
                if !key(token) || !key(user) {
                    return Err(FieldError(
                        "The Pushover app token and user key are 30 letters and digits.",
                    ));
                }
                ChannelConfig::Pushover {
                    token: token.into(),
                    user: user.into(),
                }
            }
            "ntfy" => {
                let server = match self.server.trim() {
                    "" => "https://ntfy.sh/".into(),
                    s => server_url(s)?,
                };
                if reqwest::Url::parse(&server).is_ok_and(|u| u.path() != "/") {
                    return Err(FieldError(
                        "Enter only the ntfy server, like https://ntfy.sh, and the topic in Topic.",
                    ));
                }
                let topic = self.topic.trim();
                if topic.is_empty()
                    || topic.len() > 64
                    || !topic
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                {
                    return Err(FieldError("The topic is up to 64 letters, digits, - or _."));
                }
                ChannelConfig::Ntfy {
                    server,
                    topic: topic.into(),
                    token: self.access_token.trim().into(),
                }
            }
            "gotify" => {
                let server = server_url(&self.server)?;
                let token = self.app_token.trim();
                if token.is_empty() {
                    return Err(FieldError("Enter the Gotify app token."));
                }
                ChannelConfig::Gotify {
                    server,
                    token: token.into(),
                }
            }
            "telegram" => {
                let token = self.token.trim();
                let ok = token.split_once(':').is_some_and(|(id, rest)| {
                    !id.is_empty()
                        && id.chars().all(|c| c.is_ascii_digit())
                        && !rest.is_empty()
                        && rest
                            .chars()
                            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                });
                if !ok {
                    return Err(FieldError("The bot token looks like 123456:ABC-def."));
                }
                let chat_id = self.chat_id.trim();
                if chat_id.is_empty() {
                    return Err(FieldError("Enter the chat ID."));
                }
                ChannelConfig::Telegram {
                    token: token.into(),
                    chat_id: chat_id.into(),
                }
            }
            "email" => {
                let host = self.host.trim();
                if host.is_empty() {
                    return Err(FieldError("Enter the SMTP host."));
                }
                let port = match self.port.trim() {
                    "" => 587,
                    p => p.parse().map_err(|_| FieldError("The port is a number."))?,
                };
                let tls = match self.tls.as_str() {
                    "tls" => Tls::Tls,
                    "none" => Tls::None,
                    _ => Tls::Starttls,
                };
                for addr in [&self.from, &self.to] {
                    addr.trim()
                        .parse::<lettre::message::Mailbox>()
                        .map_err(|_| FieldError("From and To must be email addresses."))?;
                }
                ChannelConfig::Email {
                    host: host.into(),
                    port,
                    tls,
                    username: self.username.trim().into(),
                    password: self.password.clone(),
                    from: self.from.trim().into(),
                    to: self.to.trim().into(),
                }
            }
            _ => return Err(FieldError("Pick a kind of channel.")),
        };
        Ok((name.into(), config))
    }
}
