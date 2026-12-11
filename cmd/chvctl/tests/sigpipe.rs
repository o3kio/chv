//! Process-level pin for #909: a reader that closes before the first write
//! must kill `chvctl` with `SIGPIPE`, not panic through `println!`.
//!
//! `CARGO_BIN_EXE_chvctl` is only exported to integration tests, which is why
//! this lives here rather than beside the disposition unit test in `main.rs`.

#![cfg(unix)]

use std::io::Read;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};

#[test]
fn closed_stdout_kills_the_binary_without_a_panic() {
    // `sleep` guarantees the read end is closed before the binary writes,
    // so the test does not race the first `write(2)`.
    let mut child = Command::new("sh")
        .args([
            "-c",
            "sleep 1; exec \"$1\" --help",
            "sh",
            env!("CARGO_BIN_EXE_chvctl"),
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn chvctl");

    // Drop the read end so the child's stdout pipe has no reader.
    drop(child.stdout.take());

    let mut stderr = String::new();
    child
        .stderr
        .take()
        .expect("piped stderr")
        .read_to_string(&mut stderr)
        .expect("read stderr");
    let status = child.wait().expect("wait for chvctl");

    assert!(
        !stderr.contains("panicked"),
        "closed stdout must not panic, stderr: {stderr}"
    );
    assert_eq!(
        status.signal(),
        Some(libc::SIGPIPE),
        "expected death by SIGPIPE, got {status:?}"
    );
}
