//! Routing options of a public component: a redirect between its domain's
//! www and apex names, basic auth, and an uploaded certificate. Caddy
//! applies them; see `crate::proxy`.

use sea_orm::{ActiveValue::Set, ColumnTrait, DatabaseConnection, DbErr, EntityTrait, QueryFilter};

use crate::{
    models::apps::{self, FormErrors},
    secrets::SecretKey,
};

/// The www name redirects to the apex domain.
pub const WWW_TO_APEX: &str = "www_to_apex";
/// The apex name redirects to the www domain.
pub const APEX_TO_WWW: &str = "apex_to_www";
/// How many days before an uploaded certificate expires the panel warns.
pub const CERT_WARN_DAYS: i64 = 14;
/// Go's bcrypt default: Caddy checks the hash on every request.
const BCRYPT_COST: u32 = 10;

/// The other name of `domain` that redirects to it, when `redirect` fits
/// the domain: `www_to_apex` needs an apex domain, `apex_to_www` a www one.
#[must_use]
pub fn alias(domain: &str, redirect: Option<&str>) -> Option<String> {
    match redirect? {
        WWW_TO_APEX if !domain.starts_with("www.") => Some(format!("www.{domain}")),
        APEX_TO_WWW => domain
            .strip_prefix("www.")
            .filter(|apex| apex.contains('.'))
            .map(String::from),
        _ => None,
    }
}

/// The slug of the app, other than `except`, that answers on `host` through
/// a redirect.
///
/// # Errors
/// Database failure.
pub async fn alias_owner(
    db: &DatabaseConnection,
    host: &str,
    except: Option<i64>,
) -> Result<Option<String>, DbErr> {
    Ok(apps::Entity::find()
        .filter(apps::Column::DomainRedirect.is_not_null())
        .all(db)
        .await?
        .into_iter()
        .filter(|a| Some(a.id) != except)
        .find(|a| {
            a.domain
                .as_deref()
                .and_then(|d| alias(d, a.domain_redirect.as_deref()))
                .as_deref()
                == Some(host)
        })
        .map(|a| a.slug))
}

/// Why the app `except` cannot have `host` as its redirect's other name:
/// "the panel's domain" or "already used by <slug>". Every path that sets a
/// domain or a redirect (the app form, the Routing card, the API) must ask.
///
/// # Errors
/// Database failure.
pub async fn alias_refused(
    db: &DatabaseConnection,
    host: &str,
    panel_domain: Option<&str>,
    except: Option<i64>,
) -> Result<Option<String>, DbErr> {
    if panel_domain == Some(host) {
        return Ok(Some("the panel's domain".into()));
    }
    let used = match apps::Entity::find()
        .filter(apps::Column::Domain.eq(host))
        .one(db)
        .await?
        .filter(|a| Some(a.id) != except)
    {
        Some(a) => Some(a.slug),
        None => alias_owner(db, host, except).await?,
    };
    Ok(used.map(|slug| format!("already used by {slug}")))
}

/// Check an uploaded certificate chain and private key, both PEM: the key
/// matches the first certificate, which has not expired at `now`.
/// Returns when it expires, in Unix seconds, and the chain re-encoded, so
/// nothing but certificates is ever stored.
///
/// # Errors
/// The reason, for the form.
pub fn check_certificate(
    cert_pem: &str,
    key_pem: &str,
    now: i64,
) -> Result<(i64, String), &'static str> {
    use base64::Engine;
    use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
    if cert_pem.contains("PRIVATE KEY") {
        return Err("Paste the private key in its own field, not with the certificate.");
    }
    let chain = CertificateDer::pem_slice_iter(cert_pem.as_bytes())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| "Paste the certificate as PEM.")?;
    let not_after = chain
        .first()
        .and_then(|c| not_after(c))
        .ok_or("Paste the certificate as PEM.")?;
    let key = PrivateKeyDer::from_pem_slice(key_pem.as_bytes())
        .map_err(|_| "Paste the private key as PEM, without a passphrase.")?;
    let signing = rustls::crypto::aws_lc_rs::default_provider()
        .key_provider
        .load_private_key(key)
        .map_err(|_| "Use an RSA, ECDSA or Ed25519 private key.")?;
    rustls::sign::CertifiedKey::new(chain.clone(), signing)
        .keys_match()
        .map_err(|_| "The private key does not match the certificate.")?;
    if not_after <= now {
        return Err("The certificate has expired.");
    }
    let pem = chain
        .iter()
        .map(|c| {
            let b64 = base64::engine::general_purpose::STANDARD.encode(c);
            let lines: Vec<&str> = b64
                .as_bytes()
                .chunks(64)
                .map(|l| std::str::from_utf8(l).unwrap_or_default())
                .collect();
            format!(
                "-----BEGIN CERTIFICATE-----\n{}\n-----END CERTIFICATE-----",
                lines.join("\n")
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok((not_after, pem))
}

/// One DER element: its tag, its content and what follows it.
fn tlv(b: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let tag = *b.first()?;
    let first = *b.get(1)?;
    let (len, start) = if first < 0x80 {
        (usize::from(first), 2)
    } else {
        let n = usize::from(first & 0x7f);
        if n == 0 || n > 4 {
            return None;
        }
        let len = b
            .get(2..2 + n)?
            .iter()
            .fold(0usize, |acc, x| acc << 8 | usize::from(*x));
        (len, 2 + n)
    };
    let end = start.checked_add(len)?;
    Some((tag, b.get(start..end)?, b.get(end..)?))
}

/// A certificate's notAfter, in Unix seconds (RFC 5280, 4.1).
fn not_after(der: &[u8]) -> Option<i64> {
    let (_, cert, _) = tlv(der)?;
    let (_, mut tbs, _) = tlv(cert)?;
    // version [0], explicit and optional
    if tbs.first() == Some(&0xa0) {
        tbs = tlv(tbs)?.2;
    }
    // serialNumber, signature, issuer
    for _ in 0..3 {
        tbs = tlv(tbs)?.2;
    }
    let (_, validity, _) = tlv(tbs)?;
    let (_, _, rest) = tlv(validity)?;
    let (tag, time, _) = tlv(rest)?;
    let format = match tag {
        0x17 => "%y%m%d%H%M%SZ",
        0x18 => "%Y%m%d%H%M%SZ",
        _ => return None,
    };
    let time = std::str::from_utf8(time).ok()?;
    chrono::NaiveDateTime::parse_from_str(time, format)
        .ok()
        .map(|t| t.and_utc().timestamp())
}

/// The routing card as typed. Empty fields keep or turn off, see `check`.
#[derive(Debug, Clone, Default, serde::Deserialize)]
pub struct RoutingForm {
    #[serde(default)]
    pub redirect: String,
    #[serde(default)]
    pub auth_user: String,
    #[serde(default)]
    pub auth_password: String,
    #[serde(default)]
    pub tls_cert: String,
    #[serde(default)]
    pub tls_key: String,
}

impl RoutingForm {
    /// Check the form against `app` and return the row to save. An empty
    /// user turns basic auth off and an empty password keeps the current
    /// one. An empty certificate removes the uploaded one and an empty key
    /// keeps the current key.
    ///
    /// # Errors
    /// `Err(Ok(errors))` for invalid input, `Err(Err(db))` for database failure.
    pub async fn check(
        &self,
        db: &DatabaseConnection,
        app: &apps::Model,
        panel_domain: Option<&str>,
        key: &SecretKey,
        now: i64,
    ) -> Result<apps::ActiveModel, Result<FormErrors, DbErr>> {
        let mut errors = FormErrors::new();
        let mut row = apps::ActiveModel {
            id: sea_orm::ActiveValue::Unchanged(app.id),
            ..Default::default()
        };
        let domain = app.domain.as_deref();

        let redirect = match self.redirect.trim() {
            "" => None,
            r @ (WWW_TO_APEX | APEX_TO_WWW) => Some(r),
            _ => {
                errors.insert("redirect", "Pick none, www to apex or apex to www.".into());
                None
            }
        };
        if let Some(r) = redirect {
            match (domain, domain.and_then(|d| alias(d, Some(r)))) {
                (None, _) => {
                    errors.insert("redirect", "Set a domain first.".into());
                }
                (Some(_), None) if r == WWW_TO_APEX => {
                    errors.insert(
                        "redirect",
                        "Set the domain to the apex name, like example.com.".into(),
                    );
                }
                (Some(_), None) => {
                    errors.insert(
                        "redirect",
                        "Set the domain to the www name, like www.example.com.".into(),
                    );
                }
                (Some(_), Some(other)) => {
                    if let Some(why) = alias_refused(db, &other, panel_domain, Some(app.id))
                        .await
                        .map_err(Err)?
                    {
                        errors.insert("redirect", format!("{other} is {why}."));
                    }
                }
            }
        }
        row.domain_redirect = Set(redirect.map(String::from));

        let user = self.auth_user.trim();
        if user.is_empty() {
            row.basic_auth_user = Set(None);
            row.basic_auth_hash = Set(None);
        } else if user.contains(':') || user.chars().any(|c| c.is_whitespace() || c.is_control()) {
            errors.insert(
                "auth_user",
                "Use a username without spaces or colons.".into(),
            );
        } else if self.auth_password.is_empty() {
            if app.basic_auth_hash.is_none() {
                errors.insert("auth_password", "Set a password.".into());
            }
            row.basic_auth_user = Set(Some(user.into()));
        } else if self.auth_password.len() > 72 {
            errors.insert("auth_password", "Use at most 72 bytes.".into());
        } else {
            let hash = bcrypt::hash(&self.auth_password, BCRYPT_COST)
                .map_err(|e| Err(DbErr::Custom(e.to_string())))?;
            row.basic_auth_user = Set(Some(user.into()));
            row.basic_auth_hash = Set(Some(hash));
        }

        let cert = self.tls_cert.trim().replace("\r\n", "\n");
        if cert.is_empty() {
            row.tls_cert = Set(None);
            row.tls_key = Set(None);
            row.tls_not_after = Set(None);
        } else if domain.is_none() {
            errors.insert("tls_cert", "Set a domain first.".into());
        } else {
            let typed = self.tls_key.trim().replace("\r\n", "\n");
            let pem = if typed.is_empty() {
                app.tls_key.as_deref().and_then(|k| key.open(k).ok())
            } else {
                Some(typed)
            };
            match pem {
                None => {
                    errors.insert("tls_key", "Paste the private key.".into());
                }
                Some(pem) => match check_certificate(&cert, &pem, now) {
                    Ok((not_after, chain)) => {
                        row.tls_key = Set(Some(key.seal(&pem)));
                        row.tls_cert = Set(Some(chain));
                        row.tls_not_after = Set(Some(not_after));
                    }
                    Err(e) => {
                        errors.insert("tls_cert", e.into());
                    }
                },
            }
        }

        if errors.is_empty() {
            Ok(row)
        } else {
            Err(Ok(errors))
        }
    }
}
