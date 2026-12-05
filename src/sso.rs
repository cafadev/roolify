//! Sign in with GitHub, Google or an OpenID Connect provider: the OAuth
//! authorization code flow with PKCE. An Admin saves each provider's client
//! in Settings > Sign-in, sealed under `sso.<provider>`. Only a verified email
//! comes back from the provider; the login controller decides who it is.

use std::time::Duration;

use async_trait::async_trait;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use loco_rs::{Error, Result};
use reqwest::Url;
use sea_orm::DatabaseConnection;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::{models::panel_secrets, secrets::SecretKey};

const TIMEOUT: Duration = Duration::from_secs(10);
const PREFIX: &str = "sso.";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Github,
    Google,
    Oidc,
}

impl Provider {
    pub const ALL: [Self; 3] = [Self::Github, Self::Google, Self::Oidc];

    #[must_use]
    pub fn parse(slug: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.slug() == slug)
    }

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Google => "google",
            Self::Oidc => "oidc",
        }
    }

    /// The name on the login button.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Github => "GitHub",
            Self::Google => "Google",
            Self::Oidc => "SSO",
        }
    }

    fn secret_name(self) -> String {
        format!("{PREFIX}{}", self.slug())
    }

    /// Authorize, token and userinfo (GitHub: emails) endpoints.
    fn endpoints(self, c: &Config) -> (&str, &str, &str) {
        match self {
            Self::Github => (
                "https://github.com/login/oauth/authorize",
                "https://github.com/login/oauth/access_token",
                "https://api.github.com/user/emails",
            ),
            Self::Google => (
                "https://accounts.google.com/o/oauth2/v2/auth",
                "https://oauth2.googleapis.com/token",
                "https://openidconnect.googleapis.com/v1/userinfo",
            ),
            Self::Oidc => (&c.authorize_url, &c.token_url, &c.userinfo_url),
        }
    }

    const fn scope(self) -> &'static str {
        match self {
            Self::Github => "user:email",
            Self::Google | Self::Oidc => "openid email profile",
        }
    }
}

/// A provider's client. No `Debug`: it carries the client secret.
#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Config {
    pub client_id: String,
    pub client_secret: String,
    /// Generic OIDC only; GitHub and Google have fixed endpoints.
    #[serde(default)]
    pub authorize_url: String,
    #[serde(default)]
    pub token_url: String,
    #[serde(default)]
    pub userinfo_url: String,
    /// When not empty, only emails at these domains sign in.
    #[serde(default)]
    pub allowed_domains: Vec<String>,
}

impl Config {
    /// Whether `email`'s domain is allowed: any, when the list is empty;
    /// else exactly one of the listed domains.
    #[must_use]
    pub fn allows(&self, email: &str) -> bool {
        let Some((_, domain)) = email.rsplit_once('@') else {
            return false;
        };
        self.allowed_domains.is_empty()
            || self
                .allowed_domains
                .iter()
                .any(|d| d.eq_ignore_ascii_case(domain))
    }
}

/// The allowed domains an Admin typed: separated by commas or whitespace,
/// a leading `@` dropped, lowercased.
///
/// # Errors
/// A value that is not a domain name.
pub fn parse_domains(raw: &str) -> std::result::Result<Vec<String>, &'static str> {
    raw.split(|c: char| c == ',' || c.is_whitespace())
        .filter(|d| !d.is_empty())
        .map(|d| {
            let d = d.strip_prefix('@').unwrap_or(d).to_lowercase();
            let label_ok = |l: &str| {
                !l.is_empty()
                    && !l.starts_with('-')
                    && !l.ends_with('-')
                    && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            };
            (d.contains('.') && d.split('.').all(label_ok))
                .then_some(d)
                .ok_or("Allowed domains must be domain names, such as company.com.")
        })
        .collect()
}

/// What the start of a sign-in leaves in the session for the callback.
#[derive(Debug, Serialize, Deserialize)]
pub struct Flow {
    pub provider: String,
    pub state: String,
    pub verifier: String,
    /// Unix seconds.
    pub at: i64,
}

/// How long a member has to finish at the provider.
pub const FLOW_SECS: i64 = 10 * 60;

impl Flow {
    /// Whether this flow belongs to a callback on `provider` with `state`
    /// at `now`: same provider, same state, started under ten minutes ago.
    #[must_use]
    pub fn matches(&self, provider: &str, state: Option<&str>, now: i64) -> bool {
        self.provider == provider
            && state.is_some_and(|s| s == self.state)
            && (0..FLOW_SECS).contains(&(now - self.at))
    }
}

/// # Errors
/// Database failure, or a value the panel key cannot open.
pub async fn load(db: &DatabaseConnection, key: &SecretKey, p: Provider) -> Result<Option<Config>> {
    let Some(sealed) = panel_secrets::sealed(db, &p.secret_name()).await? else {
        return Ok(None);
    };
    let json = key
        .open(&sealed)
        .map_err(|_| Error::string("a sign-in provider could not be decrypted"))?;
    Ok(Some(serde_json::from_str(&json)?))
}

/// # Errors
/// Database failure.
pub async fn save(db: &DatabaseConnection, key: &SecretKey, p: Provider, c: &Config) -> Result<()> {
    let json = serde_json::to_string(c)?;
    Ok(panel_secrets::save(db, key, &p.secret_name(), &json).await?)
}

/// # Errors
/// Database failure.
pub async fn delete(db: &DatabaseConnection, p: Provider) -> Result<()> {
    Ok(panel_secrets::delete(db, &p.secret_name()).await?)
}

/// The providers with a saved client, in button order.
///
/// # Errors
/// Database failure.
pub async fn configured(db: &DatabaseConnection) -> Result<Vec<Provider>> {
    let names = panel_secrets::names(db, PREFIX).await?;
    Ok(Provider::ALL
        .into_iter()
        .filter(|p| names.contains(&p.secret_name()))
        .collect())
}

/// 32 random bytes, base64url: the state and the PKCE verifier.
///
/// # Errors
/// The OS has no randomness to give.
pub fn random_token() -> Result<String> {
    let mut buf = [0u8; 32];
    getrandom::fill(&mut buf).map_err(|e| Error::string(&e.to_string()))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// The PKCE S256 challenge for `verifier` (RFC 7636).
#[must_use]
pub fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Where the browser goes to sign in at the provider.
///
/// # Errors
/// A saved authorize URL that does not parse.
pub fn authorize_url(
    p: Provider,
    c: &Config,
    redirect_uri: &str,
    state: &str,
    verifier: &str,
) -> Result<String> {
    let mut url = Url::parse(p.endpoints(c).0)
        .map_err(|_| Error::string("the authorize URL is not a URL"))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &c.client_id)
        .append_pair("redirect_uri", redirect_uri)
        .append_pair("scope", p.scope())
        .append_pair("state", state)
        .append_pair("code_challenge", &challenge(verifier))
        .append_pair("code_challenge_method", "S256");
    // Google's account picker shows only that Workspace domain.
    if let (Provider::Google, [domain]) = (p, c.allowed_domains.as_slice()) {
        url.query_pairs_mut().append_pair("hd", domain);
    }
    Ok(url.into())
}

/// Whether `raw` is an https URL, as the generic OIDC endpoints must be.
#[must_use]
pub fn is_https(raw: &str) -> bool {
    Url::parse(raw.trim()).is_ok_and(|u| u.scheme() == "https" && u.host_str().is_some())
}

/// Someone a provider vouches for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// Verified by the provider.
    pub email: String,
    pub name: Option<String>,
}

/// The verified identity in a provider's answer: GitHub's list of emails
/// (the primary one, when verified), or an OIDC userinfo document with
/// `email_verified` true. `None` without a verified email.
#[must_use]
pub fn verified(p: Provider, body: &Value) -> Option<Identity> {
    let text = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    // Some providers send the flag as a string.
    let yes = |v: &Value, k: &str| {
        v.get(k)
            .is_some_and(|f| f.as_bool() == Some(true) || f.as_str() == Some("true"))
    };
    let (email, name) = match p {
        Provider::Github => {
            let e = body
                .as_array()?
                .iter()
                .find(|e| yes(e, "primary") && yes(e, "verified"))?;
            (text(e, "email")?, None)
        }
        Provider::Google | Provider::Oidc => {
            if !yes(body, "email_verified") {
                return None;
            }
            (text(body, "email")?, text(body, "name"))
        }
    };
    let email = email.trim().to_lowercase();
    email.contains('@').then_some(Identity { email, name })
}

/// The outside calls of a sign-in; tests swap in a fake through the shared
/// store, as with `notify::Notifier`.
#[async_trait]
pub trait IdentityProvider: Send + Sync {
    /// Trade `code` for the provider's verified identity. `Ok(None)` when
    /// the account has no verified email.
    ///
    /// # Errors
    /// The provider refuses or cannot be reached. The message never holds
    /// the code, a token, the client secret or the provider's answer.
    async fn identity(
        &self,
        p: Provider,
        c: &Config,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
    ) -> Result<Option<Identity>>;
}

/// Talks to the provider over HTTPS.
#[derive(Default)]
pub struct LiveIdentityProvider;

/// `key=value&…`, form-encoded, without reqwest's `form` feature.
fn form(pairs: &[(&str, &str)]) -> String {
    let mut url = Url::parse("http://form.invalid/").expect("a constant URL");
    url.query_pairs_mut().extend_pairs(pairs);
    url.query().unwrap_or_default().to_string()
}

/// The JSON body of a 2xx answer. Errors name only the step and status.
async fn json(step: &str, req: reqwest::RequestBuilder) -> Result<Value> {
    let res = req
        .timeout(TIMEOUT)
        .header("accept", "application/json")
        .send()
        .await
        .map_err(|e| Error::string(&format!("{step}: {}", e.without_url())))?;
    if !res.status().is_success() {
        return Err(Error::string(&format!(
            "{step}: HTTP {}",
            res.status().as_u16()
        )));
    }
    let body = res
        .bytes()
        .await
        .map_err(|e| Error::string(&format!("{step}: {}", e.without_url())))?;
    serde_json::from_slice(&body).map_err(|_| Error::string(&format!("{step}: not JSON")))
}

#[async_trait]
impl IdentityProvider for LiveIdentityProvider {
    async fn identity(
        &self,
        p: Provider,
        c: &Config,
        code: &str,
        redirect_uri: &str,
        verifier: &str,
    ) -> Result<Option<Identity>> {
        let (_, token_url, info_url) = p.endpoints(c);
        let client = crate::http::client()?;
        let body = form(&[
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri),
            ("client_id", &c.client_id),
            ("client_secret", &c.client_secret),
            ("code_verifier", verifier),
        ]);
        let tokens = json(
            "token",
            client
                .post(token_url)
                .header("content-type", "application/x-www-form-urlencoded")
                .body(body),
        )
        .await?;
        // GitHub answers a refused code with 200 and an `error` field.
        let Some(access) = tokens.get("access_token").and_then(Value::as_str) else {
            return Err(Error::string("token: no access token in the answer"));
        };
        let info = json(
            "userinfo",
            client
                .get(info_url)
                .header("authorization", format!("Bearer {access}")),
        )
        .await?;
        Ok(verified(p, &info))
    }
}
