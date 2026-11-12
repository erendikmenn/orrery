//! The real `orrery` binary raises its soft open-file limit as it starts
//! (architecture section 15: 16,384 connections at once). Chaos scenario
//! C-NET-04 found a server that kept a container's soft limit of 1,024 and
//! never held more than about 1,140 connections.
//!
//! The binary starts with a soft limit of 512 and a ClickHouse that takes
//! connections and never answers, so it waits in its startup migration,
//! after the point where it raises the limit. No database is needed.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[test]
#[cfg(target_os = "linux")] // It reads /proc.
fn the_server_raises_a_low_soft_open_file_limit_as_it_starts() {
    use std::io::{ErrorKind, Read as _};
    use std::net::TcpListener;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use orrery_server::limits::WANTED_OPEN_FILES;

    const BINARY: &str = env!("CARGO_BIN_EXE_orrery");

    /// The soft and hard "Max open files" of a `/proc/<pid>/limits` file;
    /// `None` is unlimited.
    fn open_files(limits: &str) -> (Option<u64>, Option<u64>) {
        let line = limits
            .lines()
            .find(|line| line.starts_with("Max open files"))
            .expect("an open-file line");
        let mut values = line
            .trim_start_matches("Max open files")
            .split_whitespace()
            .map(|value| value.parse::<u64>().ok());
        (values.next().unwrap(), values.next().unwrap())
    }

    let (_, hard) = open_files(&std::fs::read_to_string("/proc/self/limits").unwrap());
    let expected = hard.map_or(WANTED_OPEN_FILES, |hard| hard.min(WANTED_OPEN_FILES));
    assert!(
        expected > 512,
        "the hard open-file limit ({hard:?}) leaves nothing to raise"
    );

    // A ClickHouse that accepts and never answers.
    let silent = TcpListener::bind("127.0.0.1:0").unwrap();
    silent.set_nonblocking(true).unwrap();
    let blob = tempfile::tempdir().unwrap();
    let mut child = Command::new("/bin/sh")
        .args([
            "-c",
            r#"ulimit -Sn 512 && exec "$0" "$@""#,
            BINARY,
            "--role",
            "all",
            "--listen",
            "127.0.0.1:0",
            "--otlp-grpc-listen",
            "127.0.0.1:0",
        ])
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env(
            "ORRERY_CLICKHOUSE_URL",
            format!("http://{}", silent.local_addr().unwrap()),
        )
        // Never reached: the migration waits on ClickHouse first.
        .env(
            "ORRERY_DATABASE_URL",
            "postgres://nobody:nothing@127.0.0.1:9/none",
        )
        .env(
            "ORRERY_BLOB_URL",
            format!("file://{}/", blob.path().display()),
        )
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Its first ClickHouse connection comes after the limit is raised.
    let deadline = Instant::now() + Duration::from_secs(60);
    let held = loop {
        match silent.accept() {
            Ok((socket, _)) => break socket,
            Err(err) if err.kind() == ErrorKind::WouldBlock => {}
            Err(err) => panic!("accept: {err}"),
        }
        if let Some(status) = child.try_wait().unwrap() {
            let mut log = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut log)
                .unwrap();
            panic!("orrery exited before reaching ClickHouse ({status}):\n{log}");
        }
        assert!(Instant::now() < deadline, "orrery never reached ClickHouse");
        std::thread::sleep(Duration::from_millis(20));
    };
    let limits = std::fs::read_to_string(format!("/proc/{}/limits", child.id())).unwrap();
    child.kill().unwrap();
    child.wait().unwrap();
    drop(held);

    let (soft, child_hard) = open_files(&limits);
    assert_eq!(child_hard, hard, "the hard limit is left as it was");
    assert_eq!(
        soft,
        Some(expected),
        "the soft limit rises from 512 to what the connection cap needs"
    );
}
