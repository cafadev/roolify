//! Other machines the panel deploys to. One long-lived `ssh` per server
//! forwards two local Unix sockets to it: its Docker and its Caddy's admin
//! API. Docker (through bollard or the docker CLI) and Caddy are then used
//! exactly as on the panel host. Container ports are reached through the
//! same SSH connection, one channel per probe.

use std::{
    collections::HashMap,
    net::SocketAddr,
    path::{Path, PathBuf},
    pin::Pin,
    process::Stdio,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, ReadBuf},
    process::{Child, ChildStdin, ChildStdout, Command},
};

use crate::{
    builder::{Builder, CliBuilder},
    deploy::Deps,
    engine::{DockerEngine, Engine},
    models::servers,
    proxy::{CaddyProxy, Proxy},
};

/// A byte stream to a TCP port.
pub trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

#[async_trait]
pub trait Dialer: Send + Sync {
    /// A TCP connection to `addr`, as the server's own host reaches it.
    async fn dial(&self, addr: SocketAddr) -> std::io::Result<Box<dyn Stream>>;
}

/// Plain TCP from the panel host.
pub struct TcpDialer;

#[async_trait]
impl Dialer for TcpDialer {
    async fn dial(&self, addr: SocketAddr) -> std::io::Result<Box<dyn Stream>> {
        Ok(Box::new(tokio::net::TcpStream::connect(addr).await?))
    }
}

/// What the panel uses to work on a server.
#[derive(Clone)]
pub struct Remote {
    pub engine: Arc<dyn Engine>,
    pub proxy: Arc<dyn Proxy>,
    pub builder: Arc<dyn Builder>,
    /// The server's Docker as a `DOCKER_HOST` value for the docker CLI.
    pub docker_host: String,
    pub dialer: Arc<dyn Dialer>,
    /// Runs fixed commands on the server.
    pub shell: Arc<dyn Shell>,
}

/// What a command printed, and its exit code (`None`: killed by a signal).
pub struct Ran {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

/// Runs fixed commands on a machine: the panel host, or a server through
/// its SSH master.
#[async_trait]
pub trait Shell: Send + Sync {
    /// Run `argv`. Every argument must be [`safe_arg`]: over SSH the
    /// remote shell parses the line.
    ///
    /// # Errors
    /// An unsafe argument, or a command that could not start, ran longer
    /// than [`RUN_TIMEOUT`] or printed more than [`RUN_MAX`] bytes.
    async fn run(&self, argv: &[&str]) -> std::io::Result<Ran>;
}

/// How long one command may run.
pub const RUN_TIMEOUT: Duration = Duration::from_secs(60);
/// The most a command may print on stdout.
pub const RUN_MAX: u64 = 8 << 20;

/// Letters, digits and `._:/=-`, not starting with `-` unless it is a
/// `--flag`: nothing a shell expands or splits.
#[must_use]
pub fn safe_arg(a: &str) -> bool {
    !a.is_empty()
        && (!a.starts_with('-') || a.starts_with("--"))
        && a.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/=-".contains(&b))
}

/// Run `cmd` with no stdin, at most [`RUN_TIMEOUT`] and [`RUN_MAX`].
async fn run_bounded(mut cmd: Command) -> std::io::Result<Ran> {
    use std::io::{Error as IoError, ErrorKind};
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = cmd.spawn()?;
    let (Some(out), Some(err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(IoError::other("no stdio"));
    };
    let work = async {
        let (mut o, mut e) = (Vec::new(), Vec::new());
        let (mut out, mut err) = (out.take(RUN_MAX + 1), err.take(64 << 10));
        let (a, b) = tokio::join!(out.read_to_end(&mut o), err.read_to_end(&mut e));
        a?;
        b?;
        if o.len() as u64 > RUN_MAX {
            return Err(IoError::other(format!("printed more than {RUN_MAX} bytes")));
        }
        Ok((child.wait().await?, o, e))
    };
    let (status, o, e) = tokio::time::timeout(RUN_TIMEOUT, work)
        .await
        .map_err(|_| {
            IoError::new(
                ErrorKind::TimedOut,
                format!("ran longer than {}s", RUN_TIMEOUT.as_secs()),
            )
        })??;
    Ok(Ran {
        code: status.code(),
        stdout: String::from_utf8_lossy(&o).into_owned(),
        stderr: String::from_utf8_lossy(&e).into_owned(),
    })
}

fn refuse_unsafe(argv: &[&str]) -> std::io::Result<()> {
    match argv.iter().find(|a| !safe_arg(a)) {
        Some(a) => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("refused to run an unsafe argument: {a:?}"),
        )),
        None if argv.is_empty() => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "no command",
        )),
        None => Ok(()),
    }
}

/// Commands on the panel host, without a shell.
pub struct LocalShell;

#[async_trait]
impl Shell for LocalShell {
    async fn run(&self, argv: &[&str]) -> std::io::Result<Ran> {
        refuse_unsafe(argv)?;
        let mut cmd = Command::new(argv[0]);
        cmd.args(&argv[1..]);
        run_bounded(cmd).await
    }
}

/// Commands on a server, through its master connection.
struct SshShell {
    ssh: PathBuf,
    server: servers::Model,
    dir: PathBuf,
    known_hosts: PathBuf,
}

#[async_trait]
impl Shell for SshShell {
    async fn run(&self, argv: &[&str]) -> std::io::Result<Ran> {
        refuse_unsafe(argv)?;
        let mut cmd = Command::new(&self.ssh);
        cmd.args(exec_args(
            &self.server,
            &self.dir,
            &self.known_hosts,
            &argv.join(" "),
        ));
        run_bounded(cmd).await
    }
}

#[async_trait]
pub trait Connector: Send + Sync {
    /// Reach `server`, connecting first when there is no live connection.
    async fn connect(&self, server: &servers::Model, private_key: &str) -> Result<Remote>;
    /// Close the connection to a server that changed or went away.
    async fn forget(&self, server_id: i64);
}

/// Reach `server` with its sealed key.
///
/// # Errors
/// The key cannot be opened, or the server cannot be reached.
pub async fn remote(deps: &Deps, server: &servers::Model) -> Result<Remote> {
    let key = deps
        .key
        .open(&server.ssh_key)
        .map_err(|_| Error::string("the server's SSH key could not be decrypted"))?;
    deps.connector.connect(server, &key).await
}

/// Where Docker listens on a server.
pub const REMOTE_DOCKER: &str = "/var/run/docker.sock";

/// Options every `ssh` the panel runs takes: no user config, no prompts,
/// only the given key, host keys trusted on first use and remembered.
fn common_args(known_hosts: &Path) -> Vec<String> {
    let mut out = vec!["-F".to_string(), "/dev/null".to_string()];
    for o in [
        "BatchMode=yes".to_string(),
        "IdentitiesOnly=yes".to_string(),
        "StrictHostKeyChecking=accept-new".to_string(),
        format!("UserKnownHostsFile={}", known_hosts.display()),
        "LogLevel=ERROR".to_string(),
    ] {
        out.push("-o".into());
        out.push(o);
    }
    out
}

/// `user@host`, as `ssh`'s last argument.
fn destination(server: &servers::Model) -> String {
    format!("{}@{}", server.user, server.host)
}

/// The arguments of the long-lived `ssh` to `server`: a control master
/// that forwards `dir/docker.sock` and `dir/caddy.sock` and runs nothing.
#[must_use]
pub fn tunnel_args(server: &servers::Model, dir: &Path, known_hosts: &Path) -> Vec<String> {
    let mut out = common_args(known_hosts);
    for o in [
        format!("ControlPath={}", dir.join("ctl").display()),
        "ControlMaster=yes".to_string(),
        "StreamLocalBindUnlink=yes".to_string(),
        "ExitOnForwardFailure=yes".to_string(),
        "ServerAliveInterval=15".to_string(),
        "ServerAliveCountMax=3".to_string(),
        "ConnectTimeout=10".to_string(),
    ] {
        out.push("-o".into());
        out.push(o);
    }
    out.extend([
        "-i".to_string(),
        dir.join("key").display().to_string(),
        "-p".to_string(),
        server.port.to_string(),
        "-N".to_string(),
        "-L".to_string(),
        format!("{}:{REMOTE_DOCKER}", dir.join("docker.sock").display()),
        "-L".to_string(),
        format!(
            "{}:{}",
            dir.join("caddy.sock").display(),
            crate::proxy::ADMIN_SOCKET
        ),
        "--".to_string(),
        destination(server),
    ]);
    out
}

/// The arguments of an `ssh` that connects its stdin and stdout to `addr`
/// through the control master in `dir`.
#[must_use]
pub fn dial_args(
    server: &servers::Model,
    dir: &Path,
    known_hosts: &Path,
    addr: SocketAddr,
) -> Vec<String> {
    let mut out = common_args(known_hosts);
    out.extend([
        "-o".to_string(),
        format!("ControlPath={}", dir.join("ctl").display()),
        "-o".to_string(),
        "ControlMaster=no".to_string(),
        "-p".to_string(),
        server.port.to_string(),
        "-W".to_string(),
        addr.to_string(),
        "--".to_string(),
        destination(server),
    ]);
    out
}

/// The arguments of an `ssh` that runs `command` on the server through the
/// control master in `dir`. The remote shell parses `command`: build it
/// from [`safe_arg`] words only.
#[must_use]
pub fn exec_args(
    server: &servers::Model,
    dir: &Path,
    known_hosts: &Path,
    command: &str,
) -> Vec<String> {
    let mut out = common_args(known_hosts);
    out.extend([
        "-o".to_string(),
        format!("ControlPath={}", dir.join("ctl").display()),
        "-o".to_string(),
        "ControlMaster=no".to_string(),
        "-p".to_string(),
        server.port.to_string(),
        "-T".to_string(),
        "--".to_string(),
        destination(server),
        command.to_string(),
    ]);
    out
}

/// A connection to a server: its master `ssh` and where it goes.
struct Tunnel {
    child: Child,
    target: (String, i32, String),
}

/// One server's connection, behind its own lock: a slow login holds up
/// only that server.
type Slot = Arc<tokio::sync::Mutex<Option<Tunnel>>>;

/// How long to wait before logging in again after the server rejected
/// the key `fails` times in a row: 15 s, doubling, at most 15 minutes. sshd
/// with fail2ban bans an address after a few rejected logins, and every
/// part of the panel (health checks, metrics, pages) logs in.
#[must_use]
pub fn backoff(fails: u32) -> Duration {
    const MAX: Duration = Duration::from_secs(15 * 60);
    let doublings = fails.saturating_sub(1).min(16);
    (Duration::from_secs(15) * 2u32.pow(doublings)).min(MAX)
}

/// Rejected logins by server: how many in a row, until when no new login
/// is tried, and why the last one failed.
type Rejected = Arc<std::sync::Mutex<HashMap<i64, (u32, tokio::time::Instant, String)>>>;

/// Reaches servers with the system `ssh`.
pub struct SshConnector {
    /// One directory per server under it, mode 0700.
    pub root: PathBuf,
    pub known_hosts: PathBuf,
    /// The `ssh` program; tests point it at a stand-in.
    pub ssh: PathBuf,
    tunnels: std::sync::Mutex<HashMap<i64, Slot>>,
    rejected: Rejected,
}

impl SshConnector {
    #[must_use]
    pub fn new(root: PathBuf, known_hosts: PathBuf) -> Self {
        Self {
            root,
            known_hosts,
            ssh: PathBuf::from("ssh"),
            tunnels: std::sync::Mutex::default(),
            rejected: Rejected::default(),
        }
    }

    fn dir(&self, id: i64) -> PathBuf {
        self.root.join(id.to_string())
    }

    fn slot(&self, id: i64) -> Slot {
        self.tunnels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(id)
            .or_default()
            .clone()
    }

    fn remote(&self, server: &servers::Model) -> Result<Remote> {
        let dir = self.dir(server.id);
        let sock = dir.join("docker.sock");
        let docker_host = format!("unix://{}", sock.display());
        Ok(Remote {
            engine: Arc::new(DockerEngine::at(&sock)?.swarm(server.swarm)),
            proxy: Arc::new(CaddyProxy {
                admin_socket: dir.join("caddy.sock"),
            }),
            builder: Arc::new(CliBuilder {
                known_hosts: self.known_hosts.clone(),
                docker_host: Some(docker_host.clone()),
                buildkit: format!("roolify-srv-{}", server.id),
            }),
            docker_host,
            dialer: Arc::new(SshDialer {
                server: server.clone(),
                dir: dir.clone(),
                known_hosts: self.known_hosts.clone(),
            }),
            shell: Arc::new(SshShell {
                ssh: self.ssh.clone(),
                server: server.clone(),
                dir,
                known_hosts: self.known_hosts.clone(),
            }),
        })
    }
}

/// How long `ssh` gets to log in and open its forwards.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);

/// The private key on disk for as long as this lives, however the login
/// ends: done, failed, or cut short.
pub struct KeyFile(PathBuf);

impl KeyFile {
    /// Write `private_key` to a new file of its own (mode 0600) in `dir`
    /// (mode 0700).
    ///
    /// # Errors
    /// I/O failure.
    pub async fn write(dir: &Path, private_key: &str) -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        tokio::fs::create_dir_all(dir).await?;
        tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await?;
        let path = dir.join(uuid::Uuid::new_v4().to_string());
        let mut f = tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .await?;
        let file = Self(path);
        tokio::io::AsyncWriteExt::write_all(&mut f, private_key.as_bytes()).await?;
        Ok(file)
    }

    #[must_use]
    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for KeyFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Start the master `ssh` and wait until its Docker socket is there. The
/// key is on disk only while `ssh` logs in.
async fn open_tunnel(
    ssh: &Path,
    server: &servers::Model,
    dir: &Path,
    known_hosts: &Path,
    private_key: &str,
) -> Result<Child> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::create_dir_all(dir).await?;
    tokio::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).await?;
    for f in ["key", "ctl", "docker.sock", "caddy.sock"] {
        let _ = tokio::fs::remove_file(dir.join(f)).await;
    }
    let mut f = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join("key"))
        .await?;
    let _key = KeyFile(dir.join("key"));
    tokio::io::AsyncWriteExt::write_all(&mut f, private_key.as_bytes()).await?;
    drop(f);
    let mut child = Command::new(ssh)
        .args(tunnel_args(server, dir, known_hosts))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Error::string(&format!("could not run ssh: {e}")))?;
    wait_for_forward(&mut child, &dir.join("docker.sock")).await?;
    // Read for as long as ssh runs: a pipe nobody reads fills up, and
    // ssh would then block on its next line.
    if let Some(err) = child.stderr.take() {
        tokio::spawn(drain(server.id, err));
    }
    Ok(child)
}

/// Hand each line the master writes to the debug log until it exits.
async fn drain(server: i64, err: tokio::process::ChildStderr) {
    use tokio::io::AsyncBufReadExt;
    let mut lines = tokio::io::BufReader::new(err).lines();
    while let Ok(Some(l)) = lines.next_line().await {
        tracing::debug!(server, "ssh: {l}");
    }
}

async fn wait_for_forward(child: &mut Child, sock: &Path) -> Result<()> {
    let deadline = tokio::time::Instant::now() + CONNECT_TIMEOUT;
    loop {
        if tokio::fs::try_exists(sock).await.unwrap_or(false) {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            let mut err = String::new();
            if let Some(mut e) = child.stderr.take() {
                let _ = e.read_to_string(&mut err).await;
            }
            let why = err
                .lines()
                .map(str::trim)
                .rfind(|l| !l.is_empty())
                .map_or_else(|| format!("ssh exited ({status})"), str::to_string);
            return Err(Error::string(&format!("SSH failed: {why}")));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(Error::string(&format!(
                "SSH did not connect within {}s",
                CONNECT_TIMEOUT.as_secs()
            )));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[async_trait]
impl Connector for SshConnector {
    async fn connect(&self, server: &servers::Model, private_key: &str) -> Result<Remote> {
        let target = (server.host.clone(), server.port, server.user.clone());
        let slot = self.slot(server.id);
        let (ssh, dir, known_hosts) = (
            self.ssh.clone(),
            self.dir(server.id),
            self.known_hosts.clone(),
        );
        let (s, key) = (server.clone(), private_key.to_string());
        let rejected = self.rejected.clone();
        // The login runs on its own task: a caller that stops waiting
        // (a page's 2 s status check) leaves it to finish and be kept.
        tokio::spawn(async move {
            let mut tunnel = slot.lock().await;
            let live = tunnel
                .as_mut()
                .is_some_and(|t| t.target == target && matches!(t.child.try_wait(), Ok(None)));
            if !live {
                // Dropping the old one kills its ssh.
                *tunnel = None;
                let now = tokio::time::Instant::now();
                if let Some((_, until, why)) = lock(&rejected).get(&s.id).filter(|r| r.1 > now) {
                    return Err(Error::string(&format!(
                        "{why}; next try in {}s, or click Check on the server page",
                        (*until - now).as_secs().max(1)
                    )));
                }
                let opened = open_tunnel(&ssh, &s, &dir, &known_hosts, &key).await;
                let child = match opened {
                    Ok(c) => {
                        lock(&rejected).remove(&s.id);
                        c
                    }
                    Err(e) => {
                        // Only a rejected key counts: a server that is down
                        // never reaches sshd's log.
                        let why = e.to_string();
                        if why.contains("Permission denied") {
                            let mut r = lock(&rejected);
                            let fails = r.get(&s.id).map_or(0, |x| x.0).saturating_add(1);
                            r.insert(s.id, (fails, now + backoff(fails), why));
                        }
                        return Err(e);
                    }
                };
                *tunnel = Some(Tunnel { child, target });
            }
            Ok::<(), Error>(())
        })
        .await
        .map_err(|e| Error::string(&format!("the SSH login stopped: {e}")))??;
        self.remote(server)
    }

    async fn forget(&self, server_id: i64) {
        // Waits for a login in progress, then closes it. A changed server,
        // a new key or a Check tries again at once.
        self.slot(server_id).lock().await.take();
        lock(&self.rejected).remove(&server_id);
    }
}

fn lock<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// How long a probe's `ssh -W` gets to report that the port refused.
const OPEN_WAIT: Duration = Duration::from_millis(500);

/// TCP to a server's containers through its master connection.
struct SshDialer {
    server: servers::Model,
    dir: PathBuf,
    known_hosts: PathBuf,
}

#[async_trait]
impl Dialer for SshDialer {
    async fn dial(&self, addr: SocketAddr) -> std::io::Result<Box<dyn Stream>> {
        let mut child = Command::new("ssh")
            .args(dial_args(&self.server, &self.dir, &self.known_hosts, addr))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        let (Some(w), Some(r)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(std::io::Error::other("ssh has no stdio"));
        };
        // A port that refuses makes ssh exit at once; one that accepts
        // keeps it running.
        // ponytail: a channel slower than OPEN_WAIT to fail counts as
        // open; the health check then fails on the request or retries.
        if tokio::time::timeout(OPEN_WAIT, child.wait()).await.is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                format!("{addr} refused through SSH"),
            ));
        }
        Ok(Box::new(ChildStream {
            _child: child,
            r,
            w,
        }))
    }
}

/// A process's stdout and stdin as one stream; the process ends with it.
struct ChildStream {
    _child: Child,
    r: ChildStdout,
    w: ChildStdin,
}

impl AsyncRead for ChildStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().r).poll_read(cx, buf)
    }
}

impl AsyncWrite for ChildStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        Pin::new(&mut self.get_mut().w).poll_write(cx, buf)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().w).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.get_mut().w).poll_shutdown(cx)
    }
}

/// Connect afresh, ask Docker its version, then start the network and
/// Caddy and load its routes. Returns a note for the server page, such as
/// who holds ports 80/443 there.
///
/// # Errors
/// What failed, in words for the server page.
pub async fn check(deps: &Deps, server: &servers::Model) -> Result<Option<String>> {
    deps.connector.forget(server.id).await;
    let on = deps.on(Some(server.clone())).await?;
    on.engine
        .version()
        .await
        .map_err(|e| Error::string(&format!("Docker did not answer: {e}")))?;
    crate::boot::ensure_remote_runtime(&on).await
}

/// How `known_hosts` names the server: `host`, or `[host]:port` off 22.
fn known_name(server: &servers::Model) -> String {
    if server.port == 22 {
        server.host.clone()
    } else {
        format!("[{}]:{}", server.host, server.port)
    }
}

/// The fingerprint of the host key SSH recorded for the server on first
/// use, as `ED25519 SHA256:...`, or `None` before the first connection.
pub async fn host_key(known_hosts: &Path, server: &servers::Model) -> Option<String> {
    if !tokio::fs::try_exists(known_hosts).await.unwrap_or(false) {
        return None;
    }
    let out = Command::new("ssh-keygen")
        .args(["-l", "-F", &known_name(server), "-f"])
        .arg(known_hosts)
        .stdin(Stdio::null())
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let found: Vec<String> = text
        .lines()
        .filter(|l| !l.starts_with('#'))
        .filter_map(|l| {
            let words: Vec<&str> = l.split_whitespace().collect();
            let at = words.iter().position(|w| w.starts_with("SHA256:"))?;
            Some(words[at.saturating_sub(1)..=at].join(" "))
        })
        .collect();
    (!found.is_empty()).then(|| found.join(", "))
}

/// Drop the server's recorded host key, so the next connection trusts the
/// key it is shown (a rebuilt server), and close the connection.
///
/// # Errors
/// `ssh-keygen` could not run or failed.
pub async fn forget_host_key(
    deps: &Deps,
    known_hosts: &Path,
    server: &servers::Model,
) -> Result<()> {
    deps.connector.forget(server.id).await;
    if !tokio::fs::try_exists(known_hosts).await.unwrap_or(false) {
        return Ok(());
    }
    let out = Command::new("ssh-keygen")
        .args(["-R", &known_name(server), "-f"])
        .arg(known_hosts)
        .stdin(Stdio::null())
        .output()
        .await
        .map_err(|e| Error::string(&format!("could not run ssh-keygen: {e}")))?;
    let _ = tokio::fs::remove_file(known_hosts.with_extension("old")).await;
    if out.status.success() {
        Ok(())
    } else {
        Err(Error::string(&format!(
            "ssh-keygen: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )))
    }
}
