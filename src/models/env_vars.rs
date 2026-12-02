pub use super::_entities::env_vars::{ActiveModel, Entity, Model};
use sea_orm::entity::prelude::*;
pub type EnvVars = Entity;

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

static KEY: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"^[A-Z_][A-Z0-9_]*$").unwrap());

/// # Errors
/// When `key` is not an upper-case shell variable name.
pub fn validate_key(key: &str) -> Result<(), FieldError> {
    if KEY.is_match(key) {
        Ok(())
    } else {
        Err(FieldError(
            "use upper-case letters, digits and _, not starting with a digit",
        ))
    }
}
