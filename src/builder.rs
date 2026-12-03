//! Clone and build an app from Git. The real builder shells out to the
//! tools the host already has: git, ssh-keygen, railpack and docker.

use std::{path::Path, process::Stdio};

use async_trait::async_trait;
use loco_rs::{Error, Result};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::Command,
};

/// Railpack's `BuildKit` frontend, pinned with the railpack binary.
pub const RAILPACK_FRONTEND: &str = "ghcr.io/railwayapp/railpack-frontend:v0.43.0";

/// The buildx builder Railpack builds on.
pub const BUILDKIT: &str = "roolify";

/// Built images kept per app, so a rollback needs no rebuild.
/// The most build cache kept on disk. The $4 droplet has 10 GiB in all, and
/// the OS, Docker, swap and images already take most of it.
pub const CACHE_CAP: &str = "1gb";

pub const KEEP_IMAGES: usize = 3;

pub type OnLine<'a> = &'a (dyn Fn(String) + Send + Sync);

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
    /// Build `work/src` into the image `tag`, labelled with the app.
    async fn build(&self, work: &Path, tag: &str, slug: &str, on_line: OnLine<'_>) -> Result<()>;
    /// Remove the app's built images except `keep`, and trim the build cache.
    async fn prune(&self, slug: &str, keep: &[String]) -> Result<Vec<String>>;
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
    let shown = format!("{:?}", cmd.as_std().get_program());
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| Error::string(&format!("could not run {shown}: {e}")))?;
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
    if status.success() {
        Ok(all)
    } else {
        let last = all.last().cloned().unwrap_or_else(|| status.to_string());
        Err(Error::string(&last))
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

/// The real builder.
pub struct CliBuilder {
    /// Where SSH remembers host keys it accepted on first use.
    pub known_hosts: std::path::PathBuf,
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

    async fn build(&self, work: &Path, tag: &str, slug: &str, on_line: OnLine<'_>) -> Result<()> {
        let src = work.join("src");
        let label = format!("roolify.app={slug}");
        if src.join("Dockerfile").exists() {
            on_line("Dockerfile found: docker build".into());
            run(
                Command::new("docker")
                    .args(["build", "--progress", "plain", "-t", tag, "--label", &label])
                    .arg(&src),
                on_line,
            )
            .await?;
            return Ok(());
        }
        on_line("No Dockerfile: railpack".into());
        let plan = src.join("railpack-plan.json");
        run(
            Command::new("railpack")
                .arg("prepare")
                .arg(&src)
                .arg("--plan-out")
                .arg(&plan),
            on_line,
        )
        .await?;
        // Railpack's plans need BuildKit's merge op, which Docker's
        // built-in builder lacks unless the daemon uses the containerd
        // image store: build on a BuildKit container instead.
        if run(
            Command::new("docker").args(["buildx", "inspect", BUILDKIT]),
            &quiet,
        )
        .await
        .is_err()
        {
            run(
                Command::new("docker").args([
                    "buildx",
                    "create",
                    "--name",
                    BUILDKIT,
                    "--driver",
                    "docker-container",
                ]),
                on_line,
            )
            .await?;
        }
        let built = run(
            Command::new("docker")
                .args([
                    "buildx",
                    "build",
                    "--builder",
                    BUILDKIT,
                    "--progress",
                    "plain",
                    "--load",
                ])
                .args([
                    "--build-arg",
                    &format!("BUILDKIT_SYNTAX={RAILPACK_FRONTEND}"),
                ])
                .args(["-t", tag, "--label", &label, "-f"])
                .arg(&plan)
                .arg(&src),
            on_line,
        )
        .await;
        // The BuildKit container holds memory the apps need: stop it
        // between builds. Its cache survives on its volume.
        let _ = run(
            Command::new("docker").args(["buildx", "stop", BUILDKIT]),
            &quiet,
        )
        .await;
        built.map(|_| ())
    }

    async fn prune(&self, slug: &str, keep: &[String]) -> Result<Vec<String>> {
        let images = run(
            Command::new("docker").args([
                "image",
                "ls",
                // By name, not label: Railpack's frontend drops --label.
                &format!("roolify/{slug}"),
                "--format",
                "{{.Repository}}:{{.Tag}}",
            ]),
            &quiet,
        )
        .await?;
        let mut removed = Vec::new();
        for image in images.into_iter().filter(|i| !keep.contains(i)) {
            if run(Command::new("docker").args(["image", "rm", &image]), &quiet)
                .await
                .is_ok()
            {
                removed.push(image);
            }
        }
        // --max-used-space caps the cache; the old --keep-storage now means
        // reserved space, a floor, and trims nothing.
        run(
            Command::new("docker").args(["builder", "prune", "-f", "--max-used-space", CACHE_CAP]),
            &quiet,
        )
        .await?;
        // Railpack's cache lives on its own builder, stopped between builds;
        // a stopped builder answers "driver not running" and keeps it all.
        // On a $4 droplet one Node build left 2.6 GB there and the disk at 97 %.
        // --max-used-space 1gb freed nothing there (buildx counted 795 MB of
        // a 2 GB overlay), so it all goes: the next build pulls its layers
        // again. ponytail: drop everything; keep a cache when disks allow it.
        if run(
            Command::new("docker").args(["buildx", "inspect", "--bootstrap", BUILDKIT]),
            &quiet,
        )
        .await
        .is_ok()
        {
            let pruned = run(
                Command::new("docker").args([
                    "buildx",
                    "prune",
                    "--builder",
                    BUILDKIT,
                    "-f",
                    "--all",
                ]),
                &quiet,
            )
            .await;
            let _ = run(
                Command::new("docker").args(["buildx", "stop", BUILDKIT]),
                &quiet,
            )
            .await;
            pruned?;
        }
        Ok(removed)
    }
}
