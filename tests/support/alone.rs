//! Insert a component in an App of its own, named like it, for tests that
//! only need the component.
#![allow(dead_code)]

use roolify::models::_entities::{app_groups, apps};
use sea_orm::{
    ActiveModelTrait, ActiveValue::Set, ColumnTrait, ConnectionTrait, DbErr, EntityTrait,
    QueryFilter,
};

pub trait Alone {
    async fn insert_alone<C: ConnectionTrait>(self, db: &C) -> Result<apps::Model, DbErr>;
}

impl Alone for apps::ActiveModel {
    async fn insert_alone<C: ConnectionTrait>(mut self, db: &C) -> Result<apps::Model, DbErr> {
        let slug = self.slug.clone().unwrap();
        let project_id = match self.project_id.clone() {
            Set(id) => id,
            _ => roolify::models::projects::DEFAULT_ID,
        };
        let app = app_groups::ActiveModel {
            project_id: Set(project_id),
            name: Set(slug.clone()),
            slug: Set(slug),
            ..Default::default()
        }
        .insert(db)
        .await?;
        self.group_id = Set(Some(app.id));
        self.insert(db).await
    }
}

/// Every component of App `group` runs on `server` (`None`: the panel host).
pub async fn place_on<C: ConnectionTrait>(db: &C, group: Option<i64>, server: Option<i64>) {
    apps::Entity::update_many()
        .col_expr(
            apps::Column::ServerId,
            sea_orm::sea_query::Expr::value(server),
        )
        .filter(apps::Column::GroupId.eq(group))
        .exec(db)
        .await
        .unwrap();
}
