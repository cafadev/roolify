//! `roolify login|apps|deploy|logs`: a client for a remote panel's JSON API.
//! The URL and token come from `ROOLIFY_URL` and `ROOLIFY_TOKEN` when both
//! are set (CI), else from the file `roolify login` writes.

use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Errors are the message printed before exiting non-zero.
type Result<T> = std::result::Result<T, String>;

#[derive(clap::Parser)]
#[command(name = "roolify", about = "Talk to a Roolify panel through its API")]
enum Cmd {
    /// Store the panel URL and an API token (read from `ROOLIFY_TOKEN`, stdin or a prompt)
    Login {
        /// The panel, e.g. https://panel.example.com
        url: String,
    },
    /// List apps
    Apps,
    /// Queue a deploy of a component, or of every component of an App
    Deploy {
        /// A component slug, or an App slug to deploy all of its components
        app: String,
        /// Print the logs until the deploy ends; exit non-zero if it fails
        #[arg(long)]
        wait: bool,
    },
    /// Print a deployment's status and logs
    Logs {
        /// The id `deploy` printed
        deployment: i64,
    },
}

/// What `roolify login` stores.
#[derive(Serialize, Deserialize)]
pub struct Config {
    pub url: String,
    pub token: String,
}

pub struct Client {
    pub url: String,
    pub token: String,
    /// How often `deploy --wait` asks for news.
    pub poll: Duration,
}

/// Runs a client subcommand and returns the exit code, or `None` when the
/// first argument is not one, so the Loco CLI (`start`, `task`, ...) runs.
pub async fn main() -> Option<i32> {
    let first = std::env::args().nth(1)?;
    if !["login", "apps", "deploy", "logs"].contains(&first.as_str()) {
        return None;
    }
    let done = run(<Cmd as clap::Parser>::parse()).await;
    Some(match done {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("roolify: {e}");
            1
        }
    })
}

async fn run(cmd: Cmd) -> Result<()> {
    let mut out = std::io::stdout();
    match cmd {
        Cmd::Login { url } => {
            login(&url, &read_token()?, &config_path()).await?;
            println!("Logged in to {}", url.trim_end_matches('/'));
            Ok(())
        }
        Cmd::Apps => configured()?.apps(&mut out).await,
        Cmd::Deploy { app, wait } => match configured()?.deploy(&app, wait, &mut out).await? {
            (_, true) => Ok(()),
            (id, false) => Err(format!("deploy {id} failed")),
        },
        Cmd::Logs { deployment } => configured()?.logs(deployment, &mut out).await,
    }
}

/// `$XDG_CONFIG_HOME/roolify/config.json`, else `~/.config/roolify/config.json`.
fn config_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|d| !d.is_empty())
        .map_or_else(
            || PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".config"),
            PathBuf::from,
        )
        .join("roolify/config.json")
}

fn read_token() -> Result<String> {
    let token = match std::env::var("ROOLIFY_TOKEN") {
        Ok(t) => t,
        Err(_) if std::io::stdin().is_terminal() => {
            rpassword::prompt_password("API token: ").map_err(|e| e.to_string())?
        }
        Err(_) => {
            let mut line = String::new();
            std::io::stdin()
                .read_line(&mut line)
                .map_err(|e| e.to_string())?;
            line
        }
    };
    let token = token.trim().to_string();
    if token.is_empty() {
        return Err("no token given".into());
    }
    Ok(token)
}

fn configured() -> Result<Client> {
    let cfg = match (std::env::var("ROOLIFY_URL"), std::env::var("ROOLIFY_TOKEN")) {
        (Ok(url), Ok(token)) => Config { url, token },
        _ => load(&config_path()).map_err(|e| format!("{e}; run `roolify login <url>` first"))?,
    };
    Ok(Client {
        url: cfg.url,
        token: cfg.token,
        poll: Duration::from_secs(2),
    })
}

/// # Errors
/// The file is missing or not a config.
pub fn load(path: &Path) -> Result<Config> {
    let raw = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_slice(&raw).map_err(|e| format!("{}: {e}", path.display()))
}

/// Checks the token against the panel, then saves URL and token to `path`,
/// readable by the owner only.
///
/// # Errors
/// A bad URL, a refused token, or a file that cannot be written.
pub async fn login(url: &str, token: &str, path: &Path) -> Result<()> {
    let url = url.trim_end_matches('/').to_string();
    let c = Client {
        url,
        token: token.into(),
        poll: Duration::ZERO,
    };
    c.call(reqwest::Method::GET, &["api", "apps"]).await?;
    let body = serde_json::to_vec_pretty(&Config {
        url: c.url,
        token: c.token,
    })
    .map_err(|e| e.to_string())?;
    save(path, &body).map_err(|e| format!("{}: {e}", path.display()))
}

fn save(path: &Path, body: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, 0o600);
    let mut f = o.open(path)?;
    // `mode` only applies to a new file; an older one may be looser.
    #[cfg(unix)]
    f.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
    f.write_all(body)
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}

impl Client {
    /// Calls `segments` under the panel URL; a non-2xx answer is an error
    /// carrying the panel's message.
    async fn call(&self, method: reqwest::Method, segments: &[&str]) -> Result<Value> {
        let mut url =
            reqwest::Url::parse(&self.url).map_err(|e| format!("bad URL {}: {e}", self.url))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(format!("bad URL {}: use http:// or https://", self.url));
        }
        url.path_segments_mut()
            .map_err(|()| format!("bad URL {}", self.url))?
            .pop_if_empty()
            .extend(segments);
        let res = crate::http::client()
            .map_err(|e| e.to_string())?
            .request(method, url)
            .bearer_auth(&self.token)
            .send()
            .await
            .map_err(|e| {
                // reqwest says "error sending request"; the cause says why.
                let mut cause: &dyn std::error::Error = &e;
                while let Some(s) = cause.source() {
                    cause = s;
                }
                format!("{}: {cause}", self.url)
            })?;
        let status = res.status();
        let body = res.bytes().await.map_err(|e| e.without_url().to_string())?;
        let json: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        if status.is_success() {
            return Ok(json);
        }
        let msg = json["error"].as_str().unwrap_or("no message").to_string();
        Err(match status.as_u16() {
            401 => format!("the panel refused the token: {msg}"),
            403 => format!("this token can't do that: {msg}"),
            code => format!("HTTP {code}: {msg}"),
        })
    }

    /// # Errors
    /// The call failed.
    pub async fn apps(&self, out: &mut impl Write) -> Result<()> {
        let body = self.call(reqwest::Method::GET, &["api", "apps"]).await?;
        for a in body["apps"].as_array().into_iter().flatten() {
            let cell = |k: &str| match &a[k] {
                Value::Null => "-".to_string(),
                Value::String(s) => s.clone(),
                v => v.to_string(),
            };
            writeln!(
                out,
                "{}\t{}\t{}\t{}",
                cell("slug"),
                cell("kind"),
                cell("domain"),
                cell("current_deployment_id")
            )
            .map_err(io)?;
        }
        Ok(())
    }

    /// Queues a deploy and returns its id. With `wait`, prints the logs of
    /// each deployment until it ends; the flag is false when one failed.
    ///
    /// # Errors
    /// The call failed.
    pub async fn deploy(&self, app: &str, wait: bool, out: &mut impl Write) -> Result<(i64, bool)> {
        let body = self
            .call(reqwest::Method::POST, &["api", "apps", app, "deploy"])
            .await?;
        let (id, ids) = if let Some(id) = body["deployment"]["id"].as_i64() {
            writeln!(out, "Deployment {id} queued").map_err(io)?;
            (id, vec![id])
        } else {
            let gd = &body["app_deployment"];
            let id = gd["id"]
                .as_i64()
                .ok_or("the panel answered without an id")?;
            let ids: Vec<i64> = gd["deployments"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_i64)
                .collect();
            let list: Vec<String> = ids.iter().map(i64::to_string).collect();
            writeln!(
                out,
                "App deployment {id} queued: deployments {}",
                list.join(", ")
            )
            .map_err(io)?;
            (id, ids)
        };
        let mut ok = true;
        if wait {
            for d in ids {
                ok &= self.follow(d, out).await?;
            }
        }
        Ok((id, ok))
    }

    /// Prints new log lines until the deployment ends; true when it succeeded.
    async fn follow(&self, id: i64, out: &mut impl Write) -> Result<bool> {
        let mut seen = 0;
        loop {
            let body = self.read(id).await?;
            let logs = body["logs"].as_array().map_or(&[][..], Vec::as_slice);
            for line in logs.iter().skip(seen) {
                writeln!(out, "{}", line.as_str().unwrap_or_default()).map_err(io)?;
            }
            seen = seen.max(logs.len());
            let d = &body["deployment"];
            let status = d["status"].as_str().unwrap_or_default();
            if !matches!(status, "queued" | "running") {
                writeln!(out, "Deployment {id} {status}").map_err(io)?;
                if let Some(err) = d["error"].as_str() {
                    writeln!(out, "{err}").map_err(io)?;
                }
                return Ok(status == "succeeded");
            }
            tokio::time::sleep(self.poll).await;
        }
    }

    async fn read(&self, id: i64) -> Result<Value> {
        self.call(
            reqwest::Method::GET,
            &["api", "deployments", &id.to_string()],
        )
        .await
    }

    /// # Errors
    /// The call failed.
    pub async fn logs(&self, id: i64, out: &mut impl Write) -> Result<()> {
        let body = self.read(id).await?;
        for line in body["logs"].as_array().into_iter().flatten() {
            writeln!(out, "{}", line.as_str().unwrap_or_default()).map_err(io)?;
        }
        let d = &body["deployment"];
        writeln!(
            out,
            "Deployment {id} {}",
            d["status"].as_str().unwrap_or_default()
        )
        .map_err(io)?;
        if let Some(err) = d["error"].as_str() {
            writeln!(out, "{err}").map_err(io)?;
        }
        Ok(())
    }
}
