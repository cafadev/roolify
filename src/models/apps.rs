pub use super::_entities::apps::{ActiveModel, Entity, Model};
use sea_orm::entity::prelude::*;
pub type Apps = Entity;

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }
}

// implement your read-oriented logic here
impl Model {}

// implement your write-oriented logic here
impl ActiveModel {}

// implement your custom finders, selectors oriented logic here
impl Entity {}

use std::sync::LazyLock;

use super::FieldError;

static SLUG: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z][a-z0-9-]{0,30}[a-z0-9]$").unwrap());
static LABEL: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$").unwrap());

/// # Errors
/// When `slug` is not 2 to 32 lowercase letters, digits or dashes, starting
/// with a letter and not ending with a dash.
pub fn validate_slug(slug: &str) -> Result<(), FieldError> {
    if SLUG.is_match(slug) {
        Ok(())
    } else {
        Err(FieldError(
            "use 2 to 32 lowercase letters, digits or dashes, starting with a letter",
        ))
    }
}

/// # Errors
/// When `domain` is not a lowercase host name with at least two labels.
pub fn validate_domain(domain: &str) -> Result<(), FieldError> {
    let ok = domain.len() <= 253
        && domain.split('.').count() >= 2
        && domain.split('.').all(|l| LABEL.is_match(l));
    if ok {
        Ok(())
    } else {
        Err(FieldError("use a lowercase domain like app.example.com"))
    }
}

/// # Errors
/// When `path` does not start with `/` or contains whitespace.
pub fn validate_health_path(path: &str) -> Result<(), FieldError> {
    if path.starts_with('/') && !path.chars().any(char::is_whitespace) {
        Ok(())
    } else {
        Err(FieldError("use a path that starts with /"))
    }
}
