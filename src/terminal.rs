//! A shell in a running container, for the browser terminal: which shell
//! to start, how many may be open, and the loop between the browser and
//! the shell. Typed input passes through and is never kept.

use std::{sync::Arc, time::Duration};

use futures_util::{Sink, SinkExt, Stream, StreamExt};
use loco_rs::Result;
use tokio::{
    io::AsyncWriteExt,
    sync::{mpsc, Semaphore},
    time::Instant,
};

use crate::engine::{Engine, Tty};

/// Open terminals at once, across all users. Each holds a shell process in
/// its container and a Docker connection.
pub const MAX_SESSIONS: usize = 5;
/// A terminal nobody typed in for this long is closed.
pub const IDLE: Duration = Duration::from_secs(15 * 60);
/// Largest browser message, in bytes: a paste comes as one.
pub const MAX_MESSAGE: usize = 1 << 20;
/// Browser messages waiting for the shell to read them; with
/// [`MAX_MESSAGE`], at most 2 MiB per session.
const QUEUED: usize = 2;
/// How long the browser gets to take the closing notice.
const NOTICE_TIMEOUT: Duration = Duration::from_secs(1);
/// The shells tried, in order.
const SHELLS: [&str; 2] = ["bash", "sh"];
/// How long finding a shell may take before the terminal gives up.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Places for open terminals; a held [`Place`] is one open terminal.
#[derive(Clone)]
pub struct Sessions(Arc<Semaphore>);

pub type Place = tokio::sync::OwnedSemaphorePermit;

impl Default for Sessions {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(MAX_SESSIONS)))
    }
}

impl Sessions {
    /// A place for one more terminal, or `None` when all are taken.
    #[must_use]
    pub fn try_open(&self) -> Option<Place> {
        self.0.clone().try_acquire_owned().ok()
    }
}

/// What the browser sends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Input {
    Keys(Vec<u8>),
    Resize { cols: u16, rows: u16 },
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum End {
    /// The browser left: the page closed or the connection dropped.
    Closed,
    /// The shell exited.
    Exited,
    Idle,
}

/// A shell running in a container on a TTY.
pub struct Shell {
    pub tty: Tty,
    container: String,
    program: &'static str,
    /// Its PID inside the container, as the wrapper printed it.
    pid: Option<u32>,
}

impl Shell {
    /// End the shell. With a TTY, Docker does not pass a closed input on to
    /// the process (moby#9098), so a second exec sends it SIGHUP. The shell
    /// leads the TTY's session, so the kernel then hangs up the program in
    /// front too (a running `top`).
    ///
    /// ponytail: a job sent to the background with `&` from sh (not bash)
    /// can outlive the session; kill the TTY's whole session if that shows up.
    pub async fn hang_up(self, engine: &dyn Engine) {
        hang_up(engine, &self.container, self.program, self.pid).await;
    }
}

async fn hang_up(engine: &dyn Engine, container: &str, program: &str, pid: Option<u32>) {
    let Some(pid) = pid else {
        tracing::warn!(
            container,
            "terminal shell has no known PID; it may outlive its session"
        );
        return;
    };
    // `kill` is a builtin of both shells, so the image needs no kill binary.
    let kill = format!("kill -HUP {pid}");
    match tokio::time::timeout(
        PROBE_TIMEOUT,
        engine.exec_ok(container, &[program, "-c", &kill]),
    )
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(e)) => tracing::warn!(error = %e, container, "terminal shell hang-up failed"),
        Err(_) => tracing::warn!(container, "terminal shell hang-up timed out"),
    }
}

/// The PID the wrapper prints on its first line, and whatever came after it.
async fn first_line(tty: &mut Tty) -> (Option<u32>, Vec<u8>) {
    let mut seen = Vec::new();
    while !seen.contains(&b'\n') {
        match tty.output.next().await {
            Some(Ok(chunk)) => seen.extend(chunk),
            _ => break,
        }
    }
    let Some(end) = seen.iter().position(|b| *b == b'\n') else {
        return (None, seen);
    };
    let pid = std::str::from_utf8(&seen[..end])
        .ok()
        .and_then(|l| l.trim().parse().ok())
        // Never the container's main process, whatever printed this.
        .filter(|pid: &u32| *pid > 1);
    match pid {
        Some(pid) => (Some(pid), seen.split_off(end + 1)),
        None => (None, seen),
    }
}

/// Start bash, else sh, in the running container `name`. `None` when the
/// image has neither.
///
/// # Errors
/// Docker failure, or the shell took too long to start.
pub async fn open_shell(
    engine: &dyn Engine,
    name: &str,
    cols: u16,
    rows: u16,
) -> Result<Option<Shell>> {
    let too_long = |_| loco_rs::Error::string("the shell took too long to start");
    for program in SHELLS {
        let found = tokio::time::timeout(
            PROBE_TIMEOUT,
            engine.exec_ok(name, &[program, "-c", "exit 0"]),
        )
        .await
        .map_err(too_long)??;
        if !found {
            continue;
        }
        // The wrapper prints the shell's PID, then becomes the shell: same PID.
        // No startup file runs first to print something else; the engine
        // also starts the exec with BASH_ENV empty for the wrapper itself.
        let wrapper = format!("unset BASH_ENV ENV; echo $$; exec {program}");
        let mut tty = engine
            .exec_tty(name, &[program, "-c", &wrapper], cols, rows)
            .await?;
        // ponytail: if the PID line never comes, the exec is dropped without
        // a PID to hang up, and a shell that did start stays until it exits
        // on its own. The wrapper echoes first thing, so this needs a broken
        // image; end the exec by its host PID if it ever shows up.
        let (pid, rest) = tokio::time::timeout(PROBE_TIMEOUT, first_line(&mut tty))
            .await
            .map_err(too_long)?;
        if !rest.is_empty() {
            let output = std::mem::replace(&mut tty.output, futures_util::stream::empty().boxed());
            tty.output = futures_util::stream::once(async { Ok(rest) })
                .chain(output)
                .boxed();
        }
        return Ok(Some(Shell {
            tty,
            container: name.to_string(),
            program,
            pid,
        }));
    }
    Ok(None)
}

/// Tell the browser why the session ends, if it still listens.
async fn notice<O: Sink<Vec<u8>> + Unpin>(output: &mut O, text: String) {
    let _ = tokio::time::timeout(NOTICE_TIMEOUT, output.send(text.into_bytes())).await;
}

/// Pass keys to the shell and its output to the browser until the browser
/// leaves, the shell exits, or nobody types for `idle`.
pub async fn pump<I, O>(
    engine: &dyn Engine,
    shell: Shell,
    mut input: I,
    mut output: O,
    idle: Duration,
) -> End
where
    I: Stream<Item = Input> + Unpin,
    O: Sink<Vec<u8>> + Unpin,
{
    let Shell {
        tty:
            Tty {
                id,
                output: mut shell_out,
                input: mut shell_in,
            },
        container,
        program,
        pid,
    } = shell;
    // The shell's input is written from its own task, so a paste the shell
    // reads slowly never stops this loop from passing its output on, or
    // from seeing the page close or the idle time run out.
    let (keys, mut queued) = mpsc::channel::<Vec<u8>>(QUEUED);
    let writer = tokio::spawn(async move {
        while let Some(k) = queued.recv().await {
            if shell_in.write_all(&k).await.is_err() || shell_in.flush().await.is_err() {
                break;
            }
        }
    });
    let mut waiting: Option<Vec<u8>> = None;
    let deadline = tokio::time::sleep(idle);
    tokio::pin!(deadline);
    let end = loop {
        tokio::select! {
            msg = input.next(), if waiting.is_none() => match msg {
                None => break End::Closed,
                Some(Input::Keys(k)) => {
                    deadline.as_mut().reset(Instant::now() + idle);
                    waiting = Some(k);
                }
                Some(Input::Resize { cols, rows }) => {
                    if let Err(e) = engine.resize_tty(&id, cols, rows).await {
                        tracing::debug!(error = %e, "terminal resize failed");
                    }
                }
            },
            slot = keys.reserve(), if waiting.is_some() => match (slot, waiting.take()) {
                (Ok(slot), Some(k)) => slot.send(k),
                // The writer stopped: the shell's input is gone.
                _ => break End::Exited,
            },
            chunk = shell_out.next() => match chunk {
                Some(Ok(bytes)) => {
                    // A browser that stopped reading holds the session no
                    // longer than its idle time.
                    tokio::select! {
                        sent = output.send(bytes) => if sent.is_err() { break End::Closed },
                        () = &mut deadline => break End::Idle,
                    }
                }
                Some(Err(_)) | None => {
                    notice(&mut output, "\r\n[The shell exited.]\r\n".into()).await;
                    break End::Exited;
                }
            },
            () = &mut deadline => {
                notice(&mut output, format!("\r\n[Closed after {} minutes idle.]\r\n", idle.as_secs() / 60)).await;
                break End::Idle;
            }
        }
    };
    writer.abort();
    if end != End::Exited {
        hang_up(engine, &container, program, pid).await;
    }
    end
}
