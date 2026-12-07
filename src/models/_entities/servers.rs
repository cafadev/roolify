//! `SeaORM` Entity, written to match migration m20261211_000001_servers.

use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, DeriveEntityModel, Serialize, Deserialize)]
#[sea_orm(table_name = "servers")]
pub struct Model {
    pub created_at: DateTimeWithTimeZone,
    pub updated_at: DateTimeWithTimeZone,
    #[sea_orm(primary_key)]
    pub id: i64,
    #[sea_orm(unique)]
    pub name: String,
    pub host: String,
    pub port: i32,
    pub user: String,
    /// The panel's private key for this server, sealed.
    #[serde(skip)]
    pub ssh_key: Vec<u8>,
    pub ssh_key_pub: String,
    /// unknown, ok or error, from the last check.
    pub status: String,
    pub last_error: Option<String>,
    pub checked_at: Option<DateTimeWithTimeZone>,
    /// A Swarm manager: components that can run as services do.
    pub swarm: bool,
    /// Its public components answer on `<slug>.<base_domain>` over HTTPS.
    pub base_domain: Option<String>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {}
