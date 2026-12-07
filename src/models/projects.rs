pub use super::_entities::projects::{ActiveModel, Column, Entity, Model};
use sea_orm::entity::prelude::*;
pub type Projects = Entity;

#[async_trait::async_trait]
impl ActiveModelBehavior for ActiveModel {
    async fn before_save<C>(self, _db: &C, insert: bool) -> std::result::Result<Self, DbErr>
    where
        C: ConnectionTrait,
    {
        if insert && !crate::scope::may_create_project() {
            return Err(DbErr::Custom(crate::scope::OUTSIDE.into()));
        }
        if !insert && self.updated_at.is_unchanged() {
            let mut this = self;
            this.updated_at = sea_orm::ActiveValue::Set(chrono::Utc::now().into());
            Ok(this)
        } else {
            Ok(self)
        }
    }

    /// Every project starts with one environment.
    async fn after_save<C>(model: Model, db: &C, insert: bool) -> std::result::Result<Model, DbErr>
    where
        C: ConnectionTrait,
    {
        if insert {
            super::environments::default_for(db, model.id).await?;
        }
        Ok(model)
    }
}

use super::apps::{validate_slug, FormErrors};

/// The project every app starts in, created by the migration.
pub const DEFAULT_ID: i64 = 1;

impl Model {
    /// # Errors
    /// Database failure.
    pub async fn find_by_slug(db: &DatabaseConnection, slug: &str) -> Result<Option<Self>, DbErr> {
        Entity::find().filter(Column::Slug.eq(slug)).one(db).await
    }
}

/// The project form as typed.
#[derive(Debug, Clone, Default, serde::Deserialize, serde::Serialize)]
pub struct ProjectForm {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub slug: String,
    #[serde(default)]
    pub description: String,
}

impl ProjectForm {
    /// Check the fields and return the row to save. `exclude_id` is the
    /// project being edited, which may keep its own slug.
    ///
    /// # Errors
    /// `Err(Ok(errors))` for invalid input, `Err(Err(db))` for database failure.
    pub async fn validate(
        &self,
        db: &DatabaseConnection,
        exclude_id: Option<i64>,
    ) -> Result<ActiveModel, Result<FormErrors, DbErr>> {
        let mut errors = FormErrors::new();
        let name = self.name.trim();
        let slug = self.slug.trim();
        if name.is_empty() {
            errors.insert("name", "Name is required.".into());
        }
        if let Err(e) = validate_slug(slug) {
            errors.insert("slug", e.to_string());
        } else if slug == "new" {
            errors.insert("slug", "new is reserved.".into());
        } else if let Some(other) = Model::find_by_slug(db, slug).await.map_err(Err)? {
            if Some(other.id) != exclude_id {
                errors.insert("slug", format!("{slug} is already taken."));
            }
        }
        if !errors.is_empty() {
            return Err(Ok(errors));
        }
        let description = self.description.trim();
        Ok(ActiveModel {
            name: sea_orm::ActiveValue::Set(name.to_string()),
            slug: sea_orm::ActiveValue::Set(slug.to_string()),
            description: sea_orm::ActiveValue::Set(
                (!description.is_empty()).then(|| description.to_string()),
            ),
            ..Default::default()
        })
    }
}
