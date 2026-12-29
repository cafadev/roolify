//! `roolify login|apps|deploy|up|logs|start|stop|restart`: a client for a
//! remote panel's JSON API. `roolify backup decrypt` needs no panel.
//! The URL and token come from `ROOLIFY_URL` and `ROOLIFY_TOKEN` when both
//! are set (CI), else from the file `roolify login` writes.

use std::{
    io::{IsTerminal, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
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
        /// Deploy every component of the App that component belongs to
        #[arg(long)]
        all: bool,
        /// Print the logs until the deploy ends; exit non-zero if it fails
        #[arg(long)]
        wait: bool,
        /// With --wait, give up and exit non-zero after this many seconds
        #[arg(long, default_value_t = 1800, value_name = "SECS")]
        timeout: u64,
    },
    /// Keep an App as a docker-compose.yml says, one component per service
    Up {
        /// The file [default: docker-compose.yml or compose.yaml here]
        #[arg(long, short = 'f')]
        file: Option<PathBuf>,
        /// Send the values this file has for the variables the Compose file
        /// reads; never read unless named
        #[arg(long)]
        env_file: Option<PathBuf>,
        /// Print what would change and change nothing
        #[arg(long)]
        plan: bool,
        /// Print the logs until the deploys end; exit non-zero if one fails
        #[arg(long)]
        wait: bool,
        /// With --wait, give up and exit non-zero after this many seconds
        #[arg(long, default_value_t = 1800, value_name = "SECS")]
        timeout: u64,
    },
    /// Print a deployment's status and logs (exit non-zero if it failed), or
    /// the last lines a component's running containers printed
    Logs {
        /// The id `deploy` printed, or a component slug
        target: String,
        /// For a component: how many lines, 1 to 1000
        #[arg(long, short = 'n', default_value_t = 200)]
        lines: usize,
        /// Keep printing new lines: a deployment's until it ends, a
        /// component's until its containers stop
        #[arg(long, short = 'f')]
        follow: bool,
    },
    /// Start a stopped component's containers, without a deploy
    Start { component: String },
    /// Stop a component's containers until started or deployed again
    Stop { component: String },
    /// Restart a component's containers, without a rebuild
    Restart { component: String },
    /// Work with backup objects copied out of the storage, without a panel
    Backup {
        #[command(subcommand)]
        cmd: BackupCmd,
    },
}

#[derive(clap::Subcommand)]
enum BackupCmd {
    /// Decrypt a backup object with the recovery key in `ROOLIFY_RECOVERY_KEY`
    Decrypt {
        /// The object, e.g. roolify/blog/12/dump; for WebDAV parts
        /// (dump.000, dump.001, ...) the name they share
        file: PathBuf,
        /// Where the plaintext goes; never written over [default: <file>.decrypted]
        #[arg(long)]
        out: Option<PathBuf>,
        /// The object's path in the storage, when `file` is saved elsewhere
        #[arg(long)]
        name: Option<String>,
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
    // `roolify start` with flags only is the panel itself (Loco's start);
    // `roolify start <component>` is the client.
    let component = std::env::args().nth(2).is_some_and(|a| !a.starts_with('-'));
    let client = [
        "login", "apps", "deploy", "up", "logs", "stop", "restart", "backup",
    ]
    .contains(&first.as_str())
        || (first == "start" && component);
    if !client {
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
        Cmd::Apps => configured().await?.apps(&mut out).await,
        Cmd::Deploy {
            app,
            all,
            wait,
            timeout,
        } => {
            let wait = wait.then(|| Duration::from_secs(timeout));
            let (_, failed) = configured()
                .await?
                .deploy(&app, all, wait, &mut out)
                .await?;
            all_worked(&failed)
        }
        Cmd::Up {
            file,
            env_file,
            plan,
            wait,
            timeout,
        } => {
            let file = file.map_or_else(|| compose_file(Path::new(".")), Ok)?;
            let wait = wait.then(|| Duration::from_secs(timeout));
            let failed = configured()
                .await?
                .up(&file, env_file.as_deref(), plan, wait, &mut out)
                .await?;
            all_worked(&failed)
        }
        Cmd::Logs {
            target,
            lines,
            follow,
        } => {
            let c = configured().await?;
            match (target.parse(), follow) {
                (Ok(deployment), false) => c.logs(deployment, &mut out).await,
                (Ok(deployment), true) => c.follow_logs(deployment, &mut out).await,
                (Err(_), false) => c.runtime_logs(&target, lines, &mut out).await,
                (Err(_), true) => c.follow_runtime_logs(&target, lines, &mut out).await,
            }
        }
        Cmd::Start { component } => configured().await?.act(&component, "start", &mut out).await,
        Cmd::Stop { component } => configured().await?.act(&component, "stop", &mut out).await,
        Cmd::Restart { component } => {
            configured()
                .await?
                .act(&component, "restart", &mut out)
                .await
        }
        Cmd::Backup {
            cmd: BackupCmd::Decrypt { file, out, name },
        } => {
            let key = std::env::var("ROOLIFY_RECOVERY_KEY")
                .map_err(|_| "set ROOLIFY_RECOVERY_KEY to the recovery key".to_string())?;
            let out = out.unwrap_or_else(|| {
                let mut o = file.clone().into_os_string();
                o.push(".decrypted");
                o.into()
            });
            let name = crate::backup::decrypt(&file, name.as_deref(), &out, &key)
                .await
                .map_err(|e| e.to_string())?;
            println!("decrypted {name} to {}", out.display());
            Ok(())
        }
    }
}

/// An error that names the deployments in `failed`, if any.
fn all_worked(failed: &[i64]) -> Result<()> {
    let Some(first) = failed.first() else {
        return Ok(());
    };
    let ids: Vec<String> = failed.iter().map(i64::to_string).collect();
    Err(format!(
        "deployment {} failed; see `roolify logs {first}`",
        ids.join(", ")
    ))
}

/// What applying a Compose file did, one line per change.
fn changes(done: &Value) -> Vec<String> {
    let list = |v: &Value| -> Vec<String> {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|x| x.as_str().map(String::from))
            .collect()
    };
    let mut lines: Vec<String> = Vec::new();
    for what in list(&done["creates"]) {
        lines.push(format!("+ {what}"));
    }
    for name in list(&done["variables"]) {
        lines.push(format!("~ variable {name} of the App"));
    }
    for s in done["services"].as_array().into_iter().flatten() {
        let slug = s["slug"].as_str().unwrap_or_default();
        lines.push(match s["change"].as_str() {
            Some("create") => format!("+ {slug}"),
            Some("update") => format!("~ {slug}: {}", list(&s["fields"]).join(", ")),
            _ => format!("= {slug}"),
        });
    }
    for name in list(&done["not_in_file"]) {
        lines.push(format!(
            "! {name} is not in the file any more; it keeps running until you delete it"
        ));
    }
    lines.extend(list(&done["notes"]).iter().map(|n| format!("! {n}")));
    lines
}

/// The Compose file of folder `dir`, by the names Compose looks for.
///
/// # Errors
/// There is none.
pub fn compose_file(dir: &Path) -> Result<PathBuf> {
    [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yml",
        "docker-compose.yaml",
    ]
    .iter()
    .map(|n| dir.join(n))
    .find(|p| p.is_file())
    .ok_or_else(|| "no docker-compose.yml here; name one with -f".into())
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

async fn configured() -> Result<Client> {
    let cfg = match (std::env::var("ROOLIFY_URL"), std::env::var("ROOLIFY_TOKEN")) {
        (Ok(url), Ok(token)) => Config { url, token },
        _ => load(&config_path()).map_err(|e| format!("{e}; run `roolify login <url>` first"))?,
    };
    connect(&cfg.url, &cfg.token).await
}

/// A client for the panel at `url`, once a call without the token showed
/// it is one: an `http://` URL that redirects to `https://`, or a server
/// that is not a panel, fails before the token crosses the network.
///
/// # Errors
/// The URL is not reachable, redirects, or is not a Roolify panel.
pub async fn connect(url: &str, token: &str) -> Result<Client> {
    let c = Client {
        url: url.trim_end_matches('/').to_string(),
        token: token.into(),
        poll: Duration::from_secs(2),
    };
    // A panel answers a call without a token with 401 and a JSON error.
    match c
        .raw(reqwest::Method::GET, &["api", "apps"], None, None, false)
        .await?
    {
        (reqwest::StatusCode::UNAUTHORIZED, Some(j)) if j["error"].is_string() => Ok(c),
        _ => Err(c.not_panel()),
    }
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
    let c = connect(url, token).await?;
    c.list().await?;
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

/// The CLI's own client: it never follows a redirect, because reqwest drops
/// `Authorization` on the way and the panel would answer "no token".
fn http() -> Result<&'static reqwest::Client> {
    static CLIENT: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = CLIENT.get() {
        return Ok(c);
    }
    let c = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("roolify/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("HTTPS client: {}", e.without_url()))?;
    Ok(CLIENT.get_or_init(|| c))
}

fn io(e: std::io::Error) -> String {
    e.to_string()
}

impl Client {
    /// Calls `segments` under the panel URL; a non-2xx answer is an error
    /// carrying the panel's message.
    async fn call(&self, method: reqwest::Method, segments: &[&str]) -> Result<Value> {
        self.send(method, segments, None, None).await
    }

    async fn send(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: Option<&str>,
        body: Option<&Value>,
    ) -> Result<Value> {
        let (status, json) = self.raw(method, segments, query, body, true).await?;
        if status.is_success() {
            return json.ok_or_else(|| self.not_panel());
        }
        let json = json.unwrap_or(Value::Null);
        let msg = json["error"].as_str().unwrap_or("no message").to_string();
        Err(match status.as_u16() {
            401 => format!("the panel refused the token: {msg}"),
            403 => format!("this token can't do that: {msg}"),
            code => format!("HTTP {code}: {msg}"),
        })
    }

    /// The status and JSON body (`None` when the body is not JSON) of a
    /// call; a redirect is an error, never followed.
    async fn raw(
        &self,
        method: reqwest::Method,
        segments: &[&str],
        query: Option<&str>,
        body: Option<&Value>,
        with_token: bool,
    ) -> Result<(reqwest::StatusCode, Option<Value>)> {
        let mut url =
            reqwest::Url::parse(&self.url).map_err(|e| format!("bad URL {}: {e}", self.url))?;
        if !matches!(url.scheme(), "http" | "https") {
            return Err(format!("bad URL {}: use http:// or https://", self.url));
        }
        url.path_segments_mut()
            .map_err(|()| format!("bad URL {}", self.url))?
            .pop_if_empty()
            .extend(segments);
        url.set_query(query);
        let mut req = http()?.request(method, url);
        if with_token {
            req = req.bearer_auth(&self.token);
        }
        if let Some(body) = body {
            req = req
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body.to_string());
        }
        let res = req.send().await.map_err(|e| {
            // reqwest says "error sending request"; the cause says why.
            let mut cause: &dyn std::error::Error = &e;
            while let Some(s) = cause.source() {
                cause = s;
            }
            format!("{}: {cause}", self.url)
        })?;
        let status = res.status();
        if status.is_redirection() {
            let to = res
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("another URL");
            return Err(format!(
                "the panel moved to {to}; run `roolify login` with that URL"
            ));
        }
        let body = res.bytes().await.map_err(|e| e.without_url().to_string())?;
        Ok((status, serde_json::from_slice(&body).ok()))
    }

    fn not_panel(&self) -> String {
        format!("{} did not answer like a Roolify panel", self.url)
    }

    async fn list(&self) -> Result<Vec<Value>> {
        let mut body = self.call(reqwest::Method::GET, &["api", "apps"]).await?;
        match body["apps"].take() {
            Value::Array(apps) => Ok(apps),
            _ => Err(self.not_panel()),
        }
    }

    /// # Errors
    /// The call failed.
    pub async fn apps(&self, out: &mut impl Write) -> Result<()> {
        for a in self.list().await? {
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

    /// Queues a deploy and returns its id; `all` deploys the whole App of a
    /// component. With `wait`, prints the logs of
    /// each deployment until it ends, for at most that long, and also
    /// returns the deployments that failed.
    ///
    /// # Errors
    /// The call failed, or the wait timed out.
    pub async fn deploy(
        &self,
        app: &str,
        all: bool,
        wait: Option<Duration>,
        out: &mut impl Write,
    ) -> Result<(i64, Vec<i64>)> {
        let body = self
            .send(
                reqwest::Method::POST,
                &["api", "apps", app, "deploy"],
                all.then_some("all=true"),
                None,
            )
            .await?;
        let (id, ids) = if let Some(id) = body["deployment"]["id"].as_i64() {
            writeln!(out, "Deployment {id} queued").map_err(io)?;
            (id, vec![id])
        } else {
            let gd = &body["app_deployment"];
            let id = gd["id"].as_i64().ok_or_else(|| self.not_panel())?;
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
        Ok((id, self.wait_for(&ids, wait, out).await?))
    }

    /// Prints the logs of each deployment until it ends, for at most `wait`
    /// in all, and returns those that failed. Without `wait`, returns none.
    async fn wait_for(
        &self,
        ids: &[i64],
        wait: Option<Duration>,
        out: &mut impl Write,
    ) -> Result<Vec<i64>> {
        let mut failed = Vec::new();
        if let Some(limit) = wait {
            let deadline = Instant::now() + limit;
            for d in ids {
                if !self.follow(*d, Some(deadline), out).await? {
                    failed.push(*d);
                }
            }
        }
        Ok(failed)
    }

    /// Sends the Compose file at `file` to the panel and prints what
    /// changed, or with `plan` what would. `env_file` gives the values of
    /// the variables it reads. Returns the deployments that failed, when
    /// told to `wait`.
    ///
    /// # Errors
    /// A file that cannot be read, or the call failed.
    pub async fn up(
        &self,
        file: &Path,
        env_file: Option<&Path>,
        plan: bool,
        wait: Option<Duration>,
        out: &mut impl Write,
    ) -> Result<Vec<i64>> {
        let read =
            |p: &Path| std::fs::read_to_string(p).map_err(|e| format!("{}: {e}", p.display()));
        let dir = file.parent().unwrap_or_else(|| Path::new(""));
        let compose = crate::stack::with_env_files(&read(file)?, |p| {
            std::fs::read_to_string(dir.join(p)).map_err(|e| e.to_string())
        })
        .map_err(|e| format!("{}: {e}", file.display()))?;
        let mut variables = match env_file {
            Some(p) => crate::stack::dotenv(&read(p)?),
            None => std::collections::BTreeMap::new(),
        };
        let reads = crate::stack::read(&compose, &variables)
            .map_err(|e| format!("{}: {e}", file.display()))?
            .variables;
        let in_images = crate::stack::image_variables(&compose);
        variables.retain(|k, _| reads.contains_key(k) || in_images.contains(k));
        let body = serde_json::json!({"compose": compose, "variables": variables, "dry_run": plan});
        let done = self
            .send(
                reqwest::Method::POST,
                &["api", "compose"],
                None,
                Some(&body),
            )
            .await?;
        let ids: Vec<i64> = done["deployments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_i64)
            .collect();
        for line in changes(&done) {
            writeln!(out, "{line}").map_err(io)?;
        }
        let queued: Vec<String> = ids.iter().map(i64::to_string).collect();
        let end = match (plan, ids.is_empty()) {
            (true, _) => "Nothing was changed: this is a plan".into(),
            (false, true) => "Nothing to deploy".into(),
            (false, false) => format!("Deployments {} queued", queued.join(", ")),
        };
        writeln!(out, "{end}").map_err(io)?;
        self.wait_for(&ids, wait, out).await
    }

    /// Prints new log lines until the deployment ends, or until `deadline`;
    /// true when it succeeded.
    async fn follow(
        &self,
        id: i64,
        deadline: Option<Instant>,
        out: &mut impl Write,
    ) -> Result<bool> {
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
            if deadline.is_some_and(|d| Instant::now() >= d) {
                return Err(format!(
                    "deployment {id} still {status} when the wait timed out; it goes on on the panel"
                ));
            }
            tokio::time::sleep(self.poll).await;
        }
    }

    async fn read(&self, id: i64) -> Result<Value> {
        let body = self
            .call(
                reqwest::Method::GET,
                &["api", "deployments", &id.to_string()],
            )
            .await?;
        if !body["deployment"]["status"].is_string() {
            return Err(self.not_panel());
        }
        Ok(body)
    }

    /// # Errors
    /// The call failed, or the deployment did.
    pub async fn logs(&self, id: i64, out: &mut impl Write) -> Result<()> {
        let body = self.read(id).await?;
        for line in body["logs"].as_array().into_iter().flatten() {
            writeln!(out, "{}", line.as_str().unwrap_or_default()).map_err(io)?;
        }
        let d = &body["deployment"];
        let status = d["status"].as_str().unwrap_or_default();
        writeln!(out, "Deployment {id} {status}").map_err(io)?;
        if let Some(err) = d["error"].as_str() {
            writeln!(out, "{err}").map_err(io)?;
        }
        if status == "failed" {
            return Err(format!("deployment {id} failed"));
        }
        Ok(())
    }

    /// Prints a deployment's logs as they come, until it ends.
    ///
    /// # Errors
    /// The call failed, or the deployment did.
    pub async fn follow_logs(&self, id: i64, out: &mut impl Write) -> Result<()> {
        if self.follow(id, None, out).await? {
            Ok(())
        } else {
            Err(format!("deployment {id} did not succeed"))
        }
    }

    /// Prints the last `lines` lines component `slug`'s containers printed,
    /// then each new line, asking the log endpoint every `poll`, until the
    /// containers stop.
    ///
    /// # Errors
    /// A call failed.
    pub async fn follow_runtime_logs(
        &self,
        slug: &str,
        lines: usize,
        out: &mut impl Write,
    ) -> Result<()> {
        // ponytail: the endpoint has no cursor, so each poll reads the last
        // 1000 lines and prints those newer than the last one printed; more
        // than 1000 lines between two polls loses the oldest of them. A
        // `since` query on the endpoint if that ever matters.
        let mut last: Option<chrono::DateTime<chrono::Utc>> = None;
        let mut ask = lines;
        loop {
            let query = format!("lines={ask}");
            let body = self
                .send(
                    reqwest::Method::GET,
                    &["api", "apps", slug, "logs"],
                    Some(&query),
                    None,
                )
                .await?;
            let rows = body["lines"].as_array().ok_or_else(|| self.not_panel())?;
            for l in rows {
                let at = l["at"]
                    .as_str()
                    .and_then(|a| chrono::DateTime::parse_from_rfc3339(a).ok())
                    .map(|a| a.with_timezone(&chrono::Utc));
                if last.is_some() && at <= last {
                    continue;
                }
                writeln!(out, "{}", l["text"].as_str().unwrap_or_default()).map_err(io)?;
                last = last.max(at);
            }
            if body["running"] == Value::Bool(false) {
                return writeln!(out, "{slug} is stopped").map_err(io);
            }
            ask = 1000;
            tokio::time::sleep(self.poll).await;
        }
    }

    /// Prints the last `lines` lines component `slug`'s containers printed.
    ///
    /// # Errors
    /// The call failed.
    pub async fn runtime_logs(&self, slug: &str, lines: usize, out: &mut impl Write) -> Result<()> {
        let query = format!("lines={lines}");
        let body = self
            .send(
                reqwest::Method::GET,
                &["api", "apps", slug, "logs"],
                Some(&query),
                None,
            )
            .await?;
        let rows = body["lines"].as_array().ok_or_else(|| self.not_panel())?;
        for l in rows {
            writeln!(out, "{}", l["text"].as_str().unwrap_or_default()).map_err(io)?;
        }
        if body["running"] == Value::Bool(false) {
            writeln!(out, "{slug} is stopped").map_err(io)?;
        }
        Ok(())
    }

    /// Starts, stops or restarts component `slug`; `action` is the verb.
    ///
    /// # Errors
    /// The call failed.
    pub async fn act(&self, slug: &str, action: &str, out: &mut impl Write) -> Result<()> {
        let body = self
            .call(reqwest::Method::POST, &["api", "apps", slug, action])
            .await?;
        if !body["component"]["action"].is_string() {
            return Err(self.not_panel());
        }
        writeln!(out, "{slug}: {action} started").map_err(io)
    }
}
