//! Clone and build an app from Git. The real builder shells out to the
//! tools the host already has: git, ssh-keygen, railpack and docker.

use std::{path::Path, process::Stdio};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
};

use crate::registry::Login;

/// The folder, next to `known_hosts` in the panel's data dir, where a push
/// keeps its throwaway registry login. Boot removes it, so a push cut
/// short by a crash leaves no login behind.
pub const PUSH_DIR: &str = "push";

/// Railpack's `BuildKit` frontend, pinned with the railpack binary.
pub const RAILPACK_FRONTEND: &str = "ghcr.io/railwayapp/railpack-frontend:v0.43.0";

/// The buildx builder Railpack builds on.
pub const BUILDKIT: &str = "roolify";

/// Built images kept per app, so a rollback needs no rebuild.
/// Below this much free disk after a build, the whole build cache goes. A
/// $4 droplet (10 GB) has about 3 GiB free and a Node build needs 2.6 GiB.
const SMALL_DISK: u64 = 6 * 1024 * 1024 * 1024;

/// `buildx prune` arguments for `free` bytes left on Docker's disk: keep a
/// 2 GB cache where there is room, none where there is not. (`--keep-storage`
/// now means reserved space, a floor, and trims nothing.)
#[must_use]
pub fn cache_trim_args(free: u64) -> Vec<&'static str> {
    if free < SMALL_DISK {
        vec!["--all"]
    } else {
        vec!["--max-used-space", "2gb"]
    }
}

/// Whether `docker info --format '{{json .DriverStatus}}'` shows the
/// containerd image store, whose built-in builder runs Railpack's merge ops.
#[must_use]
pub fn containerd_store(driver_status: &str) -> bool {
    driver_status.contains("io.containerd.snapshotter")
}

/// Free bytes where Docker keeps its data, or 0 when unknown (trim it all).
fn docker_free() -> u64 {
    ["/var/lib/docker", "/"]
        .iter()
        .find_map(|p| rustix::fs::statvfs(*p).ok())
        .map_or(0, |s| s.f_bavail.saturating_mul(s.f_frsize))
}

/// Trim `builder`'s cache, after a build that worked or failed alike.
async fn trim_cache(cli: &CliBuilder, builder: Option<&str>) {
    let mut cmd = cli.docker();
    match builder {
        Some(b) => cmd.args(["buildx", "prune", "--builder", b, "-f"]),
        None => cmd.args(["builder", "prune", "-f"]),
    };
    // ponytail: another server's free disk is unknown here, so it keeps the
    // 2 GB cap; read it over SSH if a small build server fills up.
    let free = if cli.docker_host.is_some() {
        u64::MAX
    } else {
        docker_free()
    };
    cmd.args(cache_trim_args(free));
    let _ = run(&mut cmd, &quiet).await;
}

pub const KEEP_IMAGES: usize = 3;

pub type OnLine<'a> = &'a (dyn Fn(String) + Send + Sync);

/// The shortest build secret value the deploy log masks; the Build form
/// refuses shorter ones.
pub const MIN_MASKED: usize = 4;

/// What `railpack prepare` sees in place of a secret's value: the plan
/// keeps only names, and the value reaches the build as a `BuildKit` secret.
pub const RAILPACK_PLACEHOLDER: &str = "roolify-build-secret";

/// How a Git component builds, from its Build settings. No `Debug`: it
/// holds the secrets' values.
#[derive(Clone, Default)]
pub struct BuildOptions {
    /// The folder of the repository the build runs in; empty is its root.
    pub dir: String,
    /// The Dockerfile, relative to `dir`; empty uses `Dockerfile` when
    /// there is one, else Railpack.
    pub dockerfile: String,
    /// Build args, as `--build-arg`.
    pub args: Vec<(String, String)>,
    /// `BuildKit` secrets by id. Their values reach the build through the
    /// `docker` process's environment, never its arguments.
    pub secrets: Vec<(String, String)>,
}

impl BuildOptions {
    /// `line` with every secret value masked, for the deploy log. Values
    /// shorter than [`MIN_MASKED`] are left alone: masking every `1` would
    /// garble the log and spell the secret out.
    #[must_use]
    pub fn redact(&self, line: &str) -> String {
        self.secrets
            .iter()
            .filter(|(_, v)| v.len() >= MIN_MASKED)
            .fold(line.to_string(), |l, (_, v)| {
                l.replace(v.as_str(), "********")
            })
    }

    /// Pass the build args and the secrets to a `docker build`. Railpack
    /// sees every variable as a secret, so `all_secret` passes the args
    /// as secrets too.
    fn pass(&self, cmd: &mut Command, all_secret: bool) {
        let (args, secrets): (&[_], Vec<_>) = if all_secret {
            (&[], self.args.iter().chain(&self.secrets).collect())
        } else {
            (&self.args, self.secrets.iter().collect())
        };
        for (k, v) in args {
            cmd.arg("--build-arg").arg(format!("{k}={v}"));
        }
        if !secrets.is_empty() {
            // Secrets need BuildKit; Docker 23+ builds with it anyway.
            cmd.env("DOCKER_BUILDKIT", "1");
        }
        for (i, (k, v)) in secrets.into_iter().enumerate() {
            // A name of our own: a secret called DOCKER_HOST must not aim
            // the build elsewhere.
            let var = format!("ROOLIFY_BUILD_SECRET_{i}");
            cmd.arg("--secret")
                .arg(format!("id={k},env={var}"))
                .env(var, v);
        }
    }
}

/// `path`, refused unless it exists inside `root`, symlinks followed.
fn inside(root: &Path, path: &Path, what: &str) -> Result<std::path::PathBuf> {
    let missing = || Error::string(&format!("{what} not found in the repository"));
    let root = root.canonicalize().map_err(|_| missing())?;
    let real = path.canonicalize().map_err(|_| missing())?;
    if real.starts_with(&root) {
        Ok(real)
    } else {
        Err(Error::string(&format!("{what} is outside the repository")))
    }
}

#[async_trait]
pub trait Builder: Send + Sync {
    /// A new ed25519 key pair: (private key in `OpenSSH` format, public key).
    async fn keygen(&self, comment: &str) -> Result<(String, String)>;
    /// Clone `branch` (or `commit` on it) into `work/src`. Returns the commit.
    /// Named `checkout` so it does not shadow `Clone::clone` on an `Arc`.
    async fn checkout(
        &self,
        url: &str,
        branch: &str,
        commit: Option<&str>,
        key: Option<&str>,
        work: &Path,
        on_line: OnLine<'_>,
    ) -> Result<String>;
    /// Build `work/src` into the image `tag`, labelled with the app, as
    /// `opts` say.
    async fn build(
        &self,
        work: &Path,
        tag: &str,
        slug: &str,
        opts: &BuildOptions,
        on_line: OnLine<'_>,
    ) -> Result<()>;
    /// Push `tag` to its registry with `login`, then remove it from this
    /// Docker: the server that runs it pulls it from the registry.
    async fn push(&self, tag: &str, login: &Login, on_line: OnLine<'_>) -> Result<()>;
    /// Remove the images whose `repository:tag` starts with `prefix`, except
    /// `keep`. Builds trim their cache.
    async fn prune(&self, prefix: &str, keep: &[String]) -> Result<Vec<String>>;
    /// What this Docker's disk holds, as `docker system df` counts it.
    async fn disk_usage(&self) -> Result<Vec<crate::disk::DiskRow>>;
    /// Remove every image no name in `keep` names (Docker refuses one a
    /// container uses), then the whole build cache.
    async fn clean(&self, keep: &[String]) -> Result<crate::disk::Cleaned>;
}

/// Run `cmd`, sending each output line to `on_line`. Fails with the last
/// line when the command exits non-zero.
/// Run `cmd` like the builder does: each output line to `on_line`, the
/// last line as the error on a non-zero exit.
///
/// # Errors
/// The command could not start or exited non-zero.
pub async fn run_cmd(cmd: &mut Command, on_line: OnLine<'_>) -> Result<Vec<String>> {
    run(cmd, on_line).await
}

async fn run(cmd: &mut Command, on_line: OnLine<'_>) -> Result<Vec<String>> {
    run_with(cmd, None, on_line).await
}

/// `run`, writing `input` to the command's standard input first.
async fn run_with(
    cmd: &mut Command,
    input: Option<&str>,
    on_line: OnLine<'_>,
) -> Result<Vec<String>> {
    let shown = format!("{:?}", cmd.as_std().get_program());
    let mut child = cmd
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        // Its own process group, so a cancel also stops what it started
        // (docker's buildx plugin, git's ssh).
        .process_group(0)
        .spawn()
        .map_err(|e| Error::string(&format!("could not run {shown}: {e}")))?;
    let group = Group(child.id());
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        tokio::io::AsyncWriteExt::write_all(&mut stdin, input.as_bytes()).await?;
    }
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let a = tokio::spawn(pump(child.stdout.take(), tx.clone()));
    let b = tokio::spawn(pump(child.stderr.take(), tx));
    let mut all = Vec::new();
    while let Some(l) = rx.recv().await {
        on_line(l.clone());
        all.push(l);
    }
    let _ = (a.await, b.await);
    let status = child
        .wait()
        .await
        .map_err(|e| Error::string(&format!("{shown}: {e}")))?;
    group.disarm();
    if status.success() {
        Ok(all)
    } else {
        let last = all.last().cloned().unwrap_or_else(|| status.to_string());
        Err(Error::string(&last))
    }
}

/// A running command's process group, killed when dropped before the
/// command ended: a cancelled build takes its children down with it.
struct Group(Option<u32>);

impl Group {
    fn disarm(mut self) {
        self.0 = None;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let pid = self
            .0
            .and_then(|p| i32::try_from(p).ok())
            .and_then(rustix::process::Pid::from_raw);
        if let Some(pid) = pid {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
    }
}

/// Forward each line of `r` until it closes.
async fn pump<R: tokio::io::AsyncRead + Unpin>(
    r: Option<R>,
    tx: tokio::sync::mpsc::UnboundedSender<String>,
) {
    if let Some(r) = r {
        let mut lines = BufReader::new(r).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            let _ = tx.send(l);
        }
    }
}

fn quiet(_: String) {}

/// `s` as one POSIX shell word.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// A digest of every variable Railpack sees, names and values.
fn secrets_hash(opts: &BuildOptions) -> String {
    use sha2::Digest;
    let mut h = sha2::Sha256::new();
    for (k, v) in opts.args.iter().chain(&opts.secrets) {
        h.update(format!("{k}={v}\n"));
    }
    h.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The real builder.
pub struct CliBuilder {
    /// Where SSH remembers host keys it accepted on first use.
    pub known_hosts: std::path::PathBuf,
    /// The Docker that builds and keeps the images, as `DOCKER_HOST`;
    /// `None` is the panel host's.
    pub docker_host: Option<String>,
    /// The buildx builder Railpack builds on. A builder belongs to the
    /// Docker it was created on, so each one has its own name.
    pub buildkit: String,
}

impl CliBuilder {
    /// The builder on the panel host's Docker.
    #[must_use]
    pub fn local(known_hosts: std::path::PathBuf) -> Self {
        Self {
            known_hosts,
            docker_host: None,
            buildkit: BUILDKIT.into(),
        }
    }

    /// A `docker` command aimed at this builder's Docker.
    fn docker(&self) -> Command {
        let mut c = Command::new("docker");
        if let Some(h) = &self.docker_host {
            c.env("DOCKER_HOST", h);
        }
        c
    }
}

#[async_trait]
impl Builder for CliBuilder {
    async fn keygen(&self, comment: &str) -> Result<(String, String)> {
        let dir = std::env::temp_dir().join(format!("roolify-key-{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await?;
        let file = dir.join("key");
        let made = run(
            Command::new("ssh-keygen")
                .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
                .arg(&file),
            &quiet,
        )
        .await;
        let keys = match made {
            Ok(_) => {
                let private = tokio::fs::read_to_string(&file).await;
                let public = tokio::fs::read_to_string(file.with_extension("pub")).await;
                private.and_then(|p| public.map(|q| (p, q.trim().to_string())))
            }
            Err(e) => Err(std::io::Error::other(e.to_string())),
        };
        let _ = tokio::fs::remove_dir_all(&dir).await;
        keys.map_err(|e| Error::string(&format!("ssh-keygen: {e}")))
    }

    async fn checkout(
        &self,
        url: &str,
        branch: &str,
        commit: Option<&str>,
        key: Option<&str>,
        work: &Path,
        on_line: OnLine<'_>,
    ) -> Result<String> {
        let src = work.join("src");
        // A retried step starts from a clean directory.
        let _ = tokio::fs::remove_dir_all(&src).await;
        tokio::fs::create_dir_all(work).await?;
        let mut ssh = None;
        if let Some(key) = key {
            let file = work.join("deploy_key");
            let _ = tokio::fs::remove_file(&file).await;
            // Created 0600, never readable by others even for a moment.
            let mut f = tokio::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&file)
                .await?;
            tokio::io::AsyncWriteExt::write_all(&mut f, key.as_bytes()).await?;
            drop(f);
            // git runs this through a shell: quote the paths.
            ssh = Some(format!(
                "ssh -i {} -o IdentitiesOnly=yes -o StrictHostKeyChecking=accept-new -o UserKnownHostsFile={}",
                shell_quote(&file.display().to_string()),
                shell_quote(&self.known_hosts.display().to_string())
            ));
        }
        let git = |args: &[&str]| {
            let mut c = Command::new("git");
            c.args(args).env("GIT_TERMINAL_PROMPT", "0");
            if let Some(s) = &ssh {
                c.env("GIT_SSH_COMMAND", s);
            }
            c
        };
        let src_s = src.display().to_string();
        run(
            &mut git(&[
                "clone",
                "--depth",
                "1",
                "--single-branch",
                "--branch",
                branch,
                url,
                &src_s,
            ]),
            on_line,
        )
        .await?;
        if let Some(sha) = commit {
            run(
                &mut git(&["-C", &src_s, "fetch", "--depth", "1", "origin", "--", sha]),
                on_line,
            )
            .await?;
            run(
                &mut git(&["-C", &src_s, "checkout", "--detach", sha]),
                on_line,
            )
            .await?;
        }
        let head = run(&mut git(&["-C", &src_s, "rev-parse", "HEAD"]), &quiet).await?;
        let _ = tokio::fs::remove_file(work.join("deploy_key")).await;
        head.last()
            .cloned()
            .ok_or_else(|| Error::string("git rev-parse printed nothing"))
    }

    async fn build(
        &self,
        work: &Path,
        tag: &str,
        slug: &str,
        opts: &BuildOptions,
        on_line: OnLine<'_>,
    ) -> Result<()> {
        let src = work.join("src");
        let dir = inside(
            &src,
            &src.join(&opts.dir),
            &format!("base directory /{}", opts.dir),
        )?;
        let label = format!("roolify.app={slug}");
        let dockerfile = if opts.dockerfile.is_empty() {
            // A Dockerfile linked to a file of the host is refused too.
            match dir.join("Dockerfile") {
                d if d.exists() => Some(inside(&src, &d, "Dockerfile")?),
                _ => None,
            }
        } else {
            Some(inside(
                &src,
                &dir.join(&opts.dockerfile),
                &format!("Dockerfile {}", opts.dockerfile),
            )?)
        };
        if let Some(file) = dockerfile {
            on_line("Dockerfile found: docker build".into());
            let mut cmd = self.docker();
            cmd.args([
                "build",
                "--progress",
                "plain",
                "-t",
                tag,
                "--label",
                &label,
                "-f",
            ])
            .arg(&file);
            opts.pass(&mut cmd, false);
            let built = run(cmd.arg(&dir), on_line).await;
            trim_cache(self, None).await;
            return built.map(|_| ());
        }
        on_line("No Dockerfile: railpack".into());
        let plan = src.join("railpack-plan.json");
        let mut prepare = Command::new("railpack");
        prepare
            .arg("prepare")
            .arg(&dir)
            .arg("--plan-out")
            .arg(&plan);
        // Railpack records the names in the plan and mounts the values as
        // BuildKit secrets. Build args are not secret and may configure
        // Railpack; a secret's value never reaches an argument list.
        for (k, v) in &opts.args {
            prepare.arg("--env").arg(format!("{k}={v}"));
        }
        for (k, _) in &opts.secrets {
            prepare
                .arg("--env")
                .arg(format!("{k}={RAILPACK_PLACEHOLDER}"));
        }
        run(&mut prepare, on_line).await?;
        // Railpack's plans need BuildKit's merge op. Docker's built-in
        // builder has it with the containerd image store (Docker 29's
        // default): build there, with no second copy of the layers. Older
        // daemons get a BuildKit container, stopped between builds.
        let info = run(
            self.docker()
                .args(["info", "--format", "{{json .DriverStatus}}"]),
            &quiet,
        )
        .await
        .unwrap_or_default()
        .join("");
        let builder = if containerd_store(&info) {
            None
        } else {
            if run(
                self.docker().args(["buildx", "inspect", &self.buildkit]),
                &quiet,
            )
            .await
            .is_err()
            {
                run(
                    self.docker().args([
                        "buildx",
                        "create",
                        "--name",
                        &self.buildkit,
                        "--driver",
                        "docker-container",
                    ]),
                    on_line,
                )
                .await?;
            }
            Some(self.buildkit.as_str())
        };
        let mut cmd = self.docker();
        cmd.args(["buildx", "build", "--progress", "plain", "--load"]);
        if let Some(b) = builder {
            cmd.args(["--builder", b]);
        }
        cmd.args([
            "--build-arg",
            &format!("BUILDKIT_SYNTAX={RAILPACK_FRONTEND}"),
        ]);
        if !opts.args.is_empty() || !opts.secrets.is_empty() {
            // Railpack's cache key for its secrets: a changed value rebuilds.
            cmd.arg("--build-arg")
                .arg(format!("secrets-hash={}", secrets_hash(opts)));
        }
        opts.pass(&mut cmd, true);
        cmd.args(["-t", tag, "--label", &label, "-f"])
            .arg(&plan)
            .arg(&dir);
        let built = run(&mut cmd, on_line).await;
        // Trim while the builder still runs (a stopped one answers "driver
        // not running" and keeps everything), whether the build worked or
        // not: a failed Node build left 2.6 GB behind on a $4 droplet.
        trim_cache(self, builder).await;
        if let Some(b) = builder {
            // The BuildKit container holds memory the apps need.
            let _ = run(self.docker().args(["buildx", "stop", b]), &quiet).await;
        }
        built.map(|_| ())
    }

    async fn push(&self, tag: &str, login: &Login, on_line: OnLine<'_>) -> Result<()> {
        // The login lives in a throwaway config on the panel: the Docker
        // that built the image never stores the password.
        let config = self
            .known_hosts
            .with_file_name(PUSH_DIR)
            .join(uuid::Uuid::new_v4().to_string());
        tokio::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&config)
            .await?;
        let pushed = async {
            // Only the outcome: Docker's warning that the login sits
            // unencrypted in the config is about the throwaway file above,
            // removed right after the push. A failure still reports its line.
            run_with(
                self.docker()
                    .arg("--config")
                    .arg(&config)
                    .args(["login", "--username", &login.username, "--password-stdin"])
                    .arg(login.server_address()),
                Some(&login.password),
                &|l: String| {
                    if l == "Login Succeeded" {
                        on_line(l);
                    }
                },
            )
            .await?;
            run(
                self.docker()
                    .arg("--config")
                    .arg(&config)
                    .args(["push", tag]),
                on_line,
            )
            .await
        }
        .await;
        let _ = tokio::fs::remove_dir_all(&config).await;
        let _ = run(self.docker().args(["image", "rm", tag]), &quiet).await;
        pushed.map(|_| ())
    }

    async fn prune(&self, prefix: &str, keep: &[String]) -> Result<Vec<String>> {
        // `repository:tag-prefix`; the repository may hold a registry port.
        let repo = prefix.rsplit_once(':').map_or(prefix, |(r, _)| r);
        let images = run(
            self.docker().args([
                "image",
                "ls",
                // By name, not label: Railpack's frontend drops --label.
                repo,
                "--format",
                "{{.Repository}}:{{.Tag}}",
            ]),
            &quiet,
        )
        .await?;
        let mut removed = Vec::new();
        for image in images
            .into_iter()
            .filter(|i| i.starts_with(prefix) && !keep.contains(i))
        {
            if run(self.docker().args(["image", "rm", &image]), &quiet)
                .await
                .is_ok()
            {
                removed.push(image);
            }
        }
        Ok(removed)
    }

    async fn disk_usage(&self) -> Result<Vec<crate::disk::DiskRow>> {
        let lines = run(
            self.docker()
                .args(["system", "df", "--format", "{{json .}}"]),
            &quiet,
        )
        .await?;
        Ok(crate::disk::parse_usage(&lines))
    }

    async fn clean(&self, keep: &[String]) -> Result<crate::disk::Cleaned> {
        let lines = run(
            self.docker().args([
                "image",
                "ls",
                "--all",
                "--digests",
                "--no-trunc",
                "--format",
                "{{json .}}",
            ]),
            &quiet,
        )
        .await?;
        let images = crate::disk::parse_images(&lines);
        let mut out = crate::disk::Cleaned::default();
        for names in crate::disk::removable(&images, keep) {
            // Refused while a container (running or not) uses it, or while
            // another image builds on it: both stay.
            if run(self.docker().args(["image", "rm"]).args(&names), &quiet)
                .await
                .is_ok()
            {
                out.images.push(names.join(" "));
            }
        }
        let cache = run(
            self.docker().args(["builder", "prune", "--all", "-f"]),
            &quiet,
        )
        .await?;
        out.cache = cache.last().cloned().unwrap_or_default();
        Ok(out)
    }
}
