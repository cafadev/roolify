mod support;

use std::time::Duration;

use futures_util::{stream, SinkExt as _, StreamExt as _};
use roolify::terminal::{open_shell, pump, End, Input, Limits, Out, Sessions, Shell};
use support::fake_engine::FakeEngine;

/// The fake shell prints its PID first, as the real wrapper does.
const HANG_UP: &str = "exec_ok c sh -c kill -HUP 42";

fn text(out: &[Out]) -> String {
    let bytes: Vec<u8> = out
        .iter()
        .filter_map(|o| match o {
            Out::Bytes(b) => Some(b.clone()),
            Out::Ping => None,
        })
        .flatten()
        .collect();
    String::from_utf8(bytes).unwrap()
}

/// The real ping timing, with `idle` as the idle time.
fn idle(idle: Duration) -> Limits {
    Limits {
        idle,
        ..Limits::default()
    }
}

async fn sh(engine: &FakeEngine) -> Shell {
    engine.set_commands(&["sh"]);
    open_shell(engine, "c", 80, 24).await.unwrap().unwrap()
}

/// `pump` must end on its own; a hang fails the test instead of the run.
async fn ends<F: std::future::Future<Output = End>>(f: F) -> End {
    tokio::time::timeout(Duration::from_secs(5), f)
        .await
        .expect("the session never ended")
}

#[tokio::test]
async fn the_shell_is_bash_when_the_image_has_it() {
    let engine = FakeEngine::default();
    let shell = open_shell(&engine, "roolify-web-1", 120, 40).await.unwrap();
    assert!(shell.is_some());
    assert!(engine.calls().contains(
        &"exec_tty roolify-web-1 bash -c unset BASH_ENV ENV; echo $$; exec bash 120x40".to_string()
    ));
}

#[tokio::test]
async fn the_shell_falls_back_to_sh() {
    let engine = FakeEngine::default();
    engine.set_commands(&["sh"]);
    open_shell(&engine, "roolify-web-1", 80, 24)
        .await
        .unwrap()
        .unwrap();
    assert!(engine.calls().contains(
        &"exec_tty roolify-web-1 sh -c unset BASH_ENV ENV; echo $$; exec sh 80x24".to_string()
    ));
}

#[tokio::test]
async fn an_image_without_a_shell_gets_none() {
    let engine = FakeEngine::default();
    engine.set_commands(&[]);
    assert!(open_shell(&engine, "roolify-web-1", 80, 24)
        .await
        .unwrap()
        .is_none());
    assert!(!engine.calls().iter().any(|c| c.starts_with("exec_tty")));
}

#[tokio::test]
async fn keys_reach_the_shell_and_its_output_reaches_the_browser() {
    let engine = FakeEngine::default();
    let shell = sh(&engine).await;
    let input = stream::iter([
        Input::Keys(b"ls\r".to_vec()),
        Input::Resize {
            cols: 100,
            rows: 30,
        },
    ])
    .chain(stream::pending());
    let mut out = Vec::new();
    let end = ends(pump(
        &engine,
        shell,
        input,
        &mut out,
        idle(Duration::from_millis(300)),
    ))
    .await;
    assert_eq!(end, End::Idle);
    let shown = text(&out);
    // The PID line the wrapper prints stays on the server.
    assert!(shown.starts_with("ls\r"), "{shown:?}");
    assert!(engine.calls().contains(&"resize_tty exec-c 100x30".into()));
}

#[tokio::test]
async fn an_idle_session_ends_with_a_notice_and_hangs_up_the_shell() {
    let engine = FakeEngine::default();
    let shell = sh(&engine).await;
    let mut out = Vec::new();
    let end = ends(pump(
        &engine,
        shell,
        stream::pending(),
        &mut out,
        idle(Duration::from_millis(50)),
    ))
    .await;
    assert_eq!(end, End::Idle);
    assert!(text(&out).contains("idle"), "{:?}", text(&out));
    assert!(engine.calls().contains(&HANG_UP.into()));
}

#[tokio::test]
async fn closing_the_page_hangs_up_the_shell() {
    let engine = FakeEngine::default();
    let shell = sh(&engine).await;
    let mut out = Vec::new();
    let end = ends(pump(
        &engine,
        shell,
        stream::empty(),
        &mut out,
        idle(Duration::from_secs(60)),
    ))
    .await;
    assert_eq!(end, End::Closed);
    assert!(engine.calls().contains(&HANG_UP.into()));
}

#[tokio::test]
async fn a_shell_that_exited_is_not_signalled() {
    // Its PID may already belong to another process.
    let engine = FakeEngine::default();
    engine.tty_exits();
    let shell = sh(&engine).await;
    let mut out = Vec::new();
    let end = ends(pump(
        &engine,
        shell,
        stream::pending(),
        &mut out,
        idle(Duration::from_secs(60)),
    ))
    .await;
    assert_eq!(end, End::Exited);
    assert!(!engine.calls().iter().any(|c| c.contains("kill")));
}

#[tokio::test]
async fn a_large_paste_does_not_wedge_the_session() {
    // The fake TTY buffers 4 KB and echoes, like a pty: a paste larger than
    // that only goes through while the echo is read.
    let engine = FakeEngine::default();
    let shell = sh(&engine).await;
    let mut out = Vec::new();
    let input = stream::iter([Input::Keys(vec![b'a'; 10_000])]);
    let end = ends(pump(
        &engine,
        shell,
        input,
        &mut out,
        idle(Duration::from_secs(60)),
    ))
    .await;
    assert_eq!(end, End::Closed);
    assert!(engine.calls().contains(&HANG_UP.into()));
}

#[tokio::test]
async fn a_browser_that_stopped_reading_does_not_hold_the_session() {
    let engine = FakeEngine::default();
    let shell = sh(&engine).await;
    // A connection that died silently: nothing sent to it ever completes.
    let stuck = futures_util::sink::drain()
        .with(|_: Out| futures_util::future::pending::<Result<Out, std::convert::Infallible>>());
    let input = stream::iter([Input::Keys(b"yes\r".to_vec())]).chain(stream::pending());
    let end = ends(pump(
        &engine,
        shell,
        input,
        stuck,
        idle(Duration::from_millis(100)),
    ))
    .await;
    assert_eq!(end, End::Idle);
    assert!(engine.calls().contains(&HANG_UP.into()));
}

/// A first line that is not a usable PID reaches the browser, and the
/// session still works; ending it signals nothing.
async fn without_a_pid(first_line: &str) {
    let engine = FakeEngine::default();
    engine.set_tty_first_line(first_line);
    let shell = sh(&engine).await;
    let mut out = Vec::new();
    let input = stream::iter([Input::Keys(b"ls\r".to_vec())]).chain(stream::pending());
    let end = ends(pump(
        &engine,
        shell,
        input,
        &mut out,
        idle(Duration::from_millis(200)),
    ))
    .await;
    assert_eq!(end, End::Idle);
    let shown = text(&out);
    assert!(shown.starts_with(&format!("{first_line}\r\n")), "{shown:?}");
    assert!(shown.contains("ls\r"), "{shown:?}");
    assert!(!engine.calls().iter().any(|c| c.contains("kill")));
}

#[tokio::test]
async fn pid_1_is_never_signalled() {
    // A startup file printing a number must not get the container's main
    // process hung up.
    without_a_pid("1").await;
    without_a_pid("0").await;
}

#[tokio::test]
async fn a_first_line_that_is_no_pid_reaches_the_browser() {
    without_a_pid("welcome").await;
    without_a_pid("").await;
}

/// Quick pings, so the tests do not wait 30 s.
fn quick_pings() -> Limits {
    Limits {
        idle: Duration::from_secs(60),
        ping: Duration::from_millis(30),
        gone: Duration::from_millis(100),
    }
}

#[tokio::test]
async fn a_browser_that_stops_answering_pings_ends_the_session() {
    // Navigated away or lost its connection without a close.
    let engine = FakeEngine::default();
    let shell = sh(&engine).await;
    let mut out = Vec::new();
    let end = ends(pump(
        &engine,
        shell,
        stream::pending(),
        &mut out,
        quick_pings(),
    ))
    .await;
    assert_eq!(end, End::Gone);
    assert!(out.contains(&Out::Ping));
    assert!(engine.calls().contains(&HANG_UP.into()));
}

#[tokio::test]
async fn pongs_keep_a_quiet_session_open_until_its_idle_time() {
    let engine = FakeEngine::default();
    let shell = sh(&engine).await;
    let pongs = stream::unfold((), |()| async {
        tokio::time::sleep(Duration::from_millis(20)).await;
        Some((Input::Alive, ()))
    });
    let mut out = Vec::new();
    let limits = Limits {
        idle: Duration::from_millis(400),
        ..quick_pings()
    };
    let end = ends(pump(&engine, shell, Box::pin(pongs), &mut out, limits)).await;
    // Alive, but nobody typed: idle, not gone.
    assert_eq!(end, End::Idle);
}

#[test]
fn sessions_are_limited_and_a_closed_one_frees_its_place() {
    let sessions = Sessions::default();
    let held: Vec<_> = (0..roolify::terminal::MAX_SESSIONS)
        .map(|_| sessions.try_open().expect("a free place"))
        .collect();
    assert!(sessions.try_open().is_none(), "over the limit");
    drop(held);
    assert!(sessions.try_open().is_some());
}
