//! TOTP second factor. The secret is sealed with the panel key like env
//! values; the ten recovery codes are kept as SHA-256 hashes and each one
//! works once. A code's time step is remembered so it cannot be replayed.

use sea_orm::{
    sea_query::Expr, ActiveModelTrait, ActiveValue::Set, ColumnTrait, Condition,
    DatabaseConnection, DbErr, EntityTrait, QueryFilter,
};
use sha2::{Digest, Sha256};
use totp_rs::{Builder, Secret, Totp};

pub use super::_entities::two_factors::{ActiveModel, Column, Entity, Model};
use crate::secrets::SecretKey;

pub const RECOVERY_CODES: usize = 10;

/// Now, in the unit of `sessions_after` and the session's sign-in time.
#[must_use]
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

impl sea_orm::ActiveModelBehavior for ActiveModel {}

/// A fresh 160-bit secret, base32 as authenticator apps show it.
#[must_use]
pub fn new_secret() -> String {
    let mut bytes = [0u8; 20];
    getrandom::fill(&mut bytes).expect("the OS has no random source");
    Secret::from(bytes).to_base32()
}

/// The TOTP for a base32 secret: SHA-1, 6 digits, 30 s steps, one step of
/// clock skew either way, as every authenticator app expects.
///
/// # Errors
/// A secret that is not base32 or is too short.
pub fn totp(secret: &str, account: &str) -> Result<Totp, String> {
    let secret = Secret::try_from_base32(secret).map_err(|e| e.to_string())?;
    Builder::new()
        .with_secret(secret)
        .with_issuer(Some("Roolify"))
        // A colon would split the otpauth label.
        .with_account_name(account.replace(':', "_"))
        .build()
        .map_err(|e| e.to_string())
}

/// The `otpauth://` URL as a QR code, rendered as inline SVG.
///
/// # Errors
/// A URL too long for a QR code.
pub fn qr_svg(url: &str) -> Result<String, String> {
    let code = qrcode::QrCode::new(url.as_bytes()).map_err(|e| e.to_string())?;
    let svg = code
        .render::<qrcode::render::svg::Color>()
        .min_dimensions(200, 200)
        .build();
    // Inline in HTML: drop the XML declaration.
    Ok(svg
        .find("<svg")
        .map_or(svg.clone(), |i| svg[i..].to_string()))
}

fn hash(code: &str) -> String {
    Sha256::digest(normalize(code).as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Codes are typed by hand: ignore dashes, spaces and case.
fn normalize(code: &str) -> String {
    code.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

/// Ten codes of 80 random bits each, shown as `XXXX-XXXX-XXXX-XXXX`.
fn recovery_codes() -> Vec<String> {
    (0..RECOVERY_CODES)
        .map(|_| {
            let mut bytes = [0u8; 10];
            getrandom::fill(&mut bytes).expect("the OS has no random source");
            let b32 = Secret::from(bytes.to_vec()).to_base32();
            b32.as_bytes()
                .chunks(4)
                .map(|c| String::from_utf8_lossy(c).into_owned())
                .collect::<Vec<_>>()
                .join("-")
        })
        .collect()
}

/// # Errors
/// Database failure.
pub async fn for_user(db: &DatabaseConnection, user_id: i64) -> Result<Option<Model>, DbErr> {
    Entity::find()
        .filter(Column::UserId.eq(user_id))
        .one(db)
        .await
}

/// The pending secret for a member who has not turned 2FA on, created on
/// first call and reused until they confirm it.
///
/// # Errors
/// Database failure, or a stored secret the key cannot open.
pub async fn pending_secret(
    db: &DatabaseConnection,
    key: &SecretKey,
    user_id: i64,
) -> Result<String, loco_rs::Error> {
    let row = for_user(db, user_id).await?;
    if let Some(sealed) = row.as_ref().and_then(|r| r.secret_sealed.as_ref()) {
        return key.open(sealed).map_err(loco_rs::Error::wrap);
    }
    let secret = new_secret();
    let mut a: ActiveModel = match row {
        Some(r) => r.into(),
        None => ActiveModel {
            user_id: Set(user_id),
            ..Default::default()
        },
    };
    a.secret_sealed = Set(Some(key.seal(&secret)));
    a.save(db).await?;
    Ok(secret)
}

/// Turn 2FA on when `code` matches the pending secret, and end every
/// session signed in before `now` (milliseconds). Returns the recovery codes
/// in the clear, this once; `None` for a wrong code, or when a reset or
/// another confirm changed the row meanwhile.
///
/// # Errors
/// Database failure, or a stored secret the key cannot open.
pub async fn confirm(
    db: &DatabaseConnection,
    key: &SecretKey,
    user_id: i64,
    account: &str,
    code: &str,
    now: i64,
) -> Result<Option<Vec<String>>, loco_rs::Error> {
    let Some(row) = for_user(db, user_id).await? else {
        return Ok(None);
    };
    let Some(sealed) = row.secret_sealed.as_ref().filter(|_| !row.enabled) else {
        return Ok(None);
    };
    let secret = key.open(sealed).map_err(loco_rs::Error::wrap)?;
    let totp = totp(&secret, account).map_err(loco_rs::Error::Message)?;
    let Some(step) = totp.check_current(code.trim()) else {
        return Ok(None);
    };
    let codes = recovery_codes();
    let hashes: Vec<String> = codes.iter().map(|c| hash(c)).collect();
    // Compare-and-set on the pending secret, so a reset racing this cannot
    // leave 2FA on without a secret.
    let done = Entity::update_many()
        .col_expr(Column::Enabled, Expr::value(true))
        .col_expr(Column::MustEnroll, Expr::value(false))
        .col_expr(
            Column::RecoveryCodes,
            Expr::value(serde_json::to_string(&hashes)?),
        )
        .col_expr(
            Column::LastStep,
            Expr::value(i64::try_from(step).unwrap_or(i64::MAX)),
        )
        .col_expr(Column::SessionsAfter, Expr::value(now))
        .filter(Column::Id.eq(row.id))
        .filter(Column::Enabled.eq(false))
        .filter(Column::SecretSealed.eq(sealed.clone()))
        .exec(db)
        .await?;
    Ok((done.rows_affected == 1).then_some(codes))
}

/// Whether `code` is the member's current TOTP code or one of their unused
/// recovery codes. A match is consumed: the same TOTP step or recovery code
/// is refused afterwards, even by a concurrent request.
///
/// # Errors
/// Database failure, or a stored secret the key cannot open.
pub async fn verify(
    db: &DatabaseConnection,
    key: &SecretKey,
    row: &Model,
    account: &str,
    code: &str,
) -> Result<bool, loco_rs::Error> {
    let Some(sealed) = row.secret_sealed.as_ref().filter(|_| row.enabled) else {
        return Ok(false);
    };
    let secret = key.open(sealed).map_err(loco_rs::Error::wrap)?;
    let totp = totp(&secret, account).map_err(loco_rs::Error::Message)?;
    if let Some(step) = totp.check_current(code.trim()) {
        let step = i64::try_from(step).unwrap_or(i64::MAX);
        // Compare-and-set on last_step: only a newer step wins, once.
        let done = Entity::update_many()
            .col_expr(Column::LastStep, Expr::value(step))
            .filter(Column::Id.eq(row.id))
            .filter(
                Condition::any()
                    .add(Column::LastStep.is_null())
                    .add(Column::LastStep.lt(step)),
            )
            .exec(db)
            .await?;
        return Ok(done.rows_affected == 1);
    }
    let mut hashes: Vec<String> = serde_json::from_str(&row.recovery_codes)?;
    let h = hash(code);
    let Some(i) = hashes.iter().position(|x| *x == h) else {
        return Ok(false);
    };
    hashes.remove(i);
    // Compare-and-set on the whole list, so a code is spent exactly once.
    let done = Entity::update_many()
        .col_expr(
            Column::RecoveryCodes,
            Expr::value(serde_json::to_string(&hashes)?),
        )
        .filter(Column::Id.eq(row.id))
        .filter(Column::RecoveryCodes.eq(row.recovery_codes.clone()))
        .exec(db)
        .await?;
    Ok(done.rows_affected == 1)
}

/// Clear the member's second factor, end their open sessions, and make
/// them set up a new one at their next sign-in.
///
/// # Errors
/// Database failure.
pub async fn reset(db: &DatabaseConnection, user_id: i64) -> Result<(), DbErr> {
    // A reset says the account may be in other hands: its API tokens go
    // first, so a failure below still leaves none working.
    use super::_entities::api_tokens;
    api_tokens::Entity::delete_many()
        .filter(api_tokens::Column::UserId.eq(user_id))
        .exec(db)
        .await?;
    let mut a: ActiveModel = match for_user(db, user_id).await? {
        Some(r) => r.into(),
        None => ActiveModel {
            user_id: Set(user_id),
            ..Default::default()
        },
    };
    a.secret_sealed = Set(None);
    a.enabled = Set(false);
    a.must_enroll = Set(true);
    a.recovery_codes = Set("[]".into());
    a.last_step = Set(None);
    a.sessions_after = Set(Some(now_ms()));
    a.save(db).await?;
    Ok(())
}

/// Whether a session the member signed in at `signed_in_at` (milliseconds)
/// is still good: false once a reset or a new factor came after it.
///
/// # Errors
/// Database failure.
pub async fn session_valid(
    db: &DatabaseConnection,
    user_id: i64,
    signed_in_at: Option<i64>,
) -> Result<bool, DbErr> {
    let after = for_user(db, user_id).await?.and_then(|r| r.sessions_after);
    Ok(after.is_none_or(|t| signed_in_at.is_some_and(|s| s >= t)))
}

/// The `panel_secrets` name of Settings > Members' "Require 2FA for
/// everyone". Sealed like the other panel settings.
const REQUIRED: &str = "require_two_factor";

/// Whether every member must have 2FA on. Off by default; a saved value the
/// panel key cannot open reads as on, so a broken row never loosens it.
///
/// # Errors
/// Database failure.
pub async fn required(db: &DatabaseConnection, key: &SecretKey) -> Result<bool, DbErr> {
    Ok(super::panel_secrets::sealed(db, REQUIRED)
        .await?
        .is_some_and(|s| key.open(&s).map_or(true, |v| v == "true")))
}

/// # Errors
/// Database failure.
pub async fn set_required(db: &DatabaseConnection, key: &SecretKey, on: bool) -> Result<(), DbErr> {
    if on {
        super::panel_secrets::save(db, key, REQUIRED, "true").await
    } else {
        super::panel_secrets::delete(db, REQUIRED).await
    }
}

/// Whether the panel requires 2FA and member `user_id` has not turned it
/// on: they may only set it up, and their API tokens wait.
///
/// # Errors
/// Database failure.
pub async fn missing(
    db: &DatabaseConnection,
    key: &SecretKey,
    user_id: i64,
) -> Result<bool, DbErr> {
    if for_user(db, user_id).await?.is_some_and(|r| r.enabled) {
        return Ok(false);
    }
    required(db, key).await
}
