//! End-to-end smoke test for the embedded terminal stack.
//!
//! It spawns a real `cmd.exe` through ConPTY and proves the whole chain that the GUI relies
//! on: pseudo console spawn, blocking pipe reads on the reader thread, VT parsing, and the
//! shared screen the panel renders. It is `#[ignore]`d because it starts a process and needs a
//! few hundred milliseconds; run it explicitly with
//! `cargo test -p onyx-terminal --test pty_smoke -- --ignored`.

// A smoke test asserts by panicking, so the workspace's `expect_used` lint is waived here: every
// `expect` below carries the sentence a failure should print. Nothing outside this test binary
// is affected.
#![allow(clippy::expect_used)]

use onyx_terminal::{ShellKind, TerminalSession, TerminalSize};
use std::time::{Duration, Instant};

/// Waits until `predicate` holds against the live screen, or the timeout elapses.
fn wait_for_screen(
    session: &TerminalSession,
    timeout: Duration,
    predicate: impl Fn(&str) -> bool,
) -> Option<String> {
    let deadline = Instant::now() + timeout;
    loop {
        let text = session.with_screen(|screen| {
            (0..screen.rows())
                .map(|row| {
                    screen
                        .row(row)
                        .iter()
                        .map(|cell| cell.ch)
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("\n")
        });
        if predicate(&text) {
            return Some(text);
        }
        if Instant::now() >= deadline {
            return None;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
#[ignore = "spawns a real cmd.exe through ConPTY"]
fn shell_output_reaches_the_screen_and_exit_is_detected() {
    let dir = tempfile::tempdir().expect("temp dir");
    let session = TerminalSession::spawn(dir.path(), ShellKind::Cmd, TerminalSize::new(80, 24))
        .expect("spawn cmd.exe through ConPTY");

    session.write(b"echo onyx-terminal-ok\r\n").expect("write");
    let screen = wait_for_screen(&session, Duration::from_secs(5), |text| {
        text.contains("onyx-terminal-ok")
    })
    .expect("echo output reached the screen");
    assert!(
        screen.contains("onyx-terminal-ok"),
        "screen did not contain the echoed text:\n{screen}"
    );

    // The prompt must come back, which means the shell is interactive, not just echoing.
    assert!(!session.poll_exited(), "cmd.exe exited after one command");

    // A typed `exit` is only visible through the process, not through output EOF.
    session.write(b"exit\r\n").expect("write exit");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut exited = false;
    while Instant::now() < deadline {
        if session.poll_exited() {
            exited = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(exited, "shell exit was not detected by poll_exited");
}

#[test]
#[ignore = "spawns a real cmd.exe through ConPTY"]
fn resize_reaches_the_shell() {
    let dir = tempfile::tempdir().expect("temp dir");
    let mut session =
        TerminalSession::spawn(dir.path(), ShellKind::Cmd, TerminalSize::new(100, 30))
            .expect("spawn cmd.exe through ConPTY");
    assert_eq!(session.size(), TerminalSize::new(100, 30));

    session.resize(TerminalSize::new(40, 12));
    assert_eq!(session.size(), TerminalSize::new(40, 12));
    session.with_screen(|screen| {
        assert_eq!(screen.cols(), 40);
        assert_eq!(screen.rows(), 12);
    });

    session.write(b"echo resized\r\n").expect("write");
    wait_for_screen(&session, Duration::from_secs(5), |text| {
        text.contains("resized")
    })
    .expect("shell kept working after the resize");
}
