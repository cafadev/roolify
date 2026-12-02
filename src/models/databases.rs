//! One-click databases: an app of a database kind with a pinned image, a
//! data volume, generated credentials and no public route.

/// A database Roolify can run.
pub struct Kind {
    pub kind: &'static str,
    pub label: &'static str,
    pub image: &'static str,
    pub port: u16,
    pub data_path: &'static str,
    /// The env var that holds the generated password.
    pub password_var: &'static str,
}

pub const KINDS: [Kind; 4] = [
    Kind {
        kind: "postgres",
        label: "PostgreSQL 17",
        image: "postgres:17-alpine",
        port: 5432,
        data_path: "/var/lib/postgresql/data",
        password_var: "POSTGRES_PASSWORD",
    },
    Kind {
        kind: "mysql",
        label: "MySQL 8.4",
        image: "mysql:8.4",
        port: 3306,
        data_path: "/var/lib/mysql",
        password_var: "MYSQL_ROOT_PASSWORD",
    },
    Kind {
        kind: "redis",
        label: "Redis 7",
        image: "redis:7-alpine",
        port: 6379,
        data_path: "/data",
        password_var: "REDIS_PASSWORD",
    },
    Kind {
        kind: "mongodb",
        label: "MongoDB 7",
        image: "mongo:7",
        port: 27017,
        data_path: "/data/db",
        password_var: "MONGO_INITDB_ROOT_PASSWORD",
    },
];

#[must_use]
pub fn find(kind: &str) -> Option<&'static Kind> {
    KINDS.iter().find(|k| k.kind == kind)
}

impl Kind {
    /// The env vars a fresh database starts with.
    #[must_use]
    pub fn env(&self, password: &str) -> Vec<(String, String)> {
        let mut env = vec![(self.password_var.to_string(), password.to_string())];
        match self.kind {
            // The official Redis image takes no password variable: pass the
            // server flags through REDIS_ARGS, with append-only persistence.
            "redis" => env.push((
                "REDIS_ARGS".into(),
                format!("--requirepass {password} --appendonly yes"),
            )),
            "mongodb" => env.push(("MONGO_INITDB_ROOT_USERNAME".into(), "root".into())),
            _ => {}
        }
        env
    }

    /// How an app on the Roolify network connects, with `password` in it.
    #[must_use]
    pub fn url(&self, host: &str, password: &str) -> String {
        let port = self.port;
        match self.kind {
            "postgres" => format!("postgres://postgres:{password}@{host}:{port}/postgres"),
            "mysql" => format!("mysql://root:{password}@{host}:{port}/mysql"),
            "redis" => format!("redis://default:{password}@{host}:{port}"),
            _ => format!("mongodb://root:{password}@{host}:{port}/?authSource=admin"),
        }
    }
}

/// 32 hex characters from a random UUID: easy to paste, nothing to escape.
#[must_use]
pub fn new_password() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}
