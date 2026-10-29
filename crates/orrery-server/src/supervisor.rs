//! Local mode supervises the Python worker
//! (`docs/adr/0015-local-mode-supervises-the-python-worker.md`).
//!
//! With `ORRERY_WORKER_COMMAND` set, `orrery --role all` runs that command
//! with `/bin/sh -c` in a process group of its own, standard output and
//! error inherited, and an environment without orrery's secrets or
//! provider keys plus `ORRERY_WORKER_URL` and `ORRERY_WORKER_TOKEN` (an
//! ephemeral worker token only this process accepts). When the worker
//! exits it is started again after a backoff that doubles while it keeps
//! failing and resets after a long enough run. Stopping sends SIGTERM to
//! the process group, waits, then sends SIGKILL.

use std::ffi::OsString;
use std::process::{ExitStatus, Stdio};
use std::time::{Duration, Instant};

use orrery_core::secret::SecretString;
use tokio::process::{Child, Command};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// How the worker is run.
#[derive(Clone, Debug)]
pub struct SupervisorConfig {
    /// The shell command.
    pub command: String,
    /// orrery's URL, as the worker reaches it.
    pub url: String,
    /// The worker's token (never logged).
    pub token: SecretString,
    /// The environment the worker's is made from (the process's own).
    pub base_env: Vec<(OsString, OsString)>,
    /// How long a stop waits after SIGTERM before SIGKILL.
    pub stop_timeout: Duration,
    /// The first restart delay.
    pub initial_backoff: Duration,
    /// The longest restart delay.
    pub max_backoff: Duration,
    /// A run at least this long resets the delay.
    pub reset_after: Duration,
}

impl SupervisorConfig {
    /// The defaults of ADR 0015: restarts after 1 s doubling to 60 s,
    /// reset after 60 s of running.
    pub fn new(command: String, url: String, token: SecretString, stop_timeout: Duration) -> Self {
        Self {
            command,
            url,
            token,
            base_env: std::env::vars_os().collect(),
            stop_timeout,
            initial_backoff: Duration::from_secs(1),
            max_backoff: Duration::from_secs(60),
            reset_after: Duration::from_secs(60),
        }
    }
}

/// Whether the worker must not inherit the variable `name`: orrery's
/// settings (except the worker's own), cloud credentials, database URLs
/// and anything named like a secret.
pub fn scrubbed(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if upper.starts_with("ORRERY_") {
        return !upper.starts_with("ORRERY_WORKER_") || upper == "ORRERY_WORKER_COMMAND";
    }
    upper.starts_with("AWS_")
        || upper == "DATABASE_URL"
        || ["_KEY", "_TOKEN", "_SECRET", "_PASSWORD"]
            .iter()
            .any(|suffix| upper.ends_with(suffix))
}

/// The worker's shutdown grace unless the environment sets one: half of
/// the stop timeout, so that it releases its unfinished jobs before it
/// is killed.
const GRACE: &str = "ORRERY_WORKER_SHUTDOWN_GRACE_SECONDS";

/// The worker's environment: `base` without what [`scrubbed`] names (or
/// what is not text), plus the worker's URL, token and (unless set)
/// shutdown grace.
pub fn worker_env(config: &SupervisorConfig) -> Vec<(OsString, OsString)> {
    let mut env: Vec<(OsString, OsString)> = config
        .base_env
        .iter()
        .filter(|(name, _)| name.to_str().is_some_and(|name| !scrubbed(name)))
        .cloned()
        .collect();
    if !env.iter().any(|(name, _)| name == GRACE) {
        let grace = (config.stop_timeout / 2).as_secs();
        env.push((GRACE.into(), grace.to_string().into()));
    }
    env.push(("ORRERY_WORKER_URL".into(), config.url.clone().into()));
    env.push((
        "ORRERY_WORKER_TOKEN".into(),
        config.token.expose().clone().into(),
    ));
    env
}

/// The running supervisor.
#[derive(Debug)]
pub struct Supervisor {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl Supervisor {
    /// Starts the worker (and restarts it whenever it exits).
    pub fn start(config: SupervisorConfig) -> Self {
        let (stop, stopped) = watch::channel(false);
        let task = tokio::spawn(supervise(config, stopped));
        Self { stop, task }
    }

    /// Stops the worker: SIGTERM to its process group, SIGKILL after the
    /// stop timeout; returns when it has exited.
    pub async fn stop(self) {
        let _ = self.stop.send(true);
        if let Err(err) = self.task.await {
            tracing::error!(error = %err, "the worker supervisor failed");
        }
    }
}

fn spawn(config: &SupervisorConfig) -> std::io::Result<Child> {
    let mut command = Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(&config.command)
        .env_clear()
        .envs(worker_env(config))
        .stdin(Stdio::null())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    command.spawn()
}

/// Sends `signal` to the child's process group.
#[cfg(unix)]
fn signal_group(child: &Child, signal: rustix::process::Signal) {
    let Some(pid) = child
        .id()
        .and_then(|id| i32::try_from(id).ok())
        .and_then(rustix::process::Pid::from_raw)
    else {
        return;
    };
    if let Err(err) = rustix::process::kill_process_group(pid, signal) {
        tracing::debug!(error = %err, "signalling the worker failed");
    }
}

/// Stops `child`: SIGTERM, then SIGKILL after `timeout`.
async fn terminate(mut child: Child, timeout: Duration) {
    #[cfg(unix)]
    signal_group(&child, rustix::process::Signal::TERM);
    #[cfg(not(unix))]
    let _ = child.start_kill();
    match tokio::time::timeout(timeout, child.wait()).await {
        Ok(Ok(status)) => tracing::info!(status = %describe(status), "the worker stopped"),
        Ok(Err(err)) => tracing::warn!(error = %err, "waiting for the worker failed"),
        Err(_) => {
            tracing::warn!(
                timeout_ms = timeout.as_millis(),
                "the worker did not stop in time; killing it"
            );
            #[cfg(unix)]
            signal_group(&child, rustix::process::Signal::KILL);
            let _ = child.start_kill();
            let _ = child.wait().await;
        }
    }
}

fn describe(status: ExitStatus) -> String {
    match status.code() {
        Some(code) => format!("exit code {code}"),
        None => "killed by a signal".to_owned(),
    }
}

/// Waits `delay`, or until stopped; whether it was stopped.
async fn pause(stopped: &mut watch::Receiver<bool>, delay: Duration) -> bool {
    tokio::select! {
        // Stopped, or the supervisor's handle is gone: either way, stop.
        _ = stopped.wait_for(|stop| *stop) => true,
        () = tokio::time::sleep(delay) => false,
    }
}

async fn supervise(config: SupervisorConfig, mut stopped: watch::Receiver<bool>) {
    let mut backoff = config.initial_backoff;
    loop {
        if *stopped.borrow() {
            return;
        }
        let mut child = match spawn(&config) {
            Ok(child) => child,
            Err(err) => {
                tracing::error!(error = %err, retry_in_ms = backoff.as_millis(), "starting the worker failed");
                if pause(&mut stopped, backoff).await {
                    return;
                }
                backoff = (backoff * 2).min(config.max_backoff);
                continue;
            }
        };
        tracing::info!(pid = child.id(), "worker started");
        let started = Instant::now();
        let exited = tokio::select! {
            status = child.wait() => Some(status),
            _ = stopped.wait_for(|stop| *stop) => None,
        };
        let Some(status) = exited else {
            terminate(child, config.stop_timeout).await;
            return;
        };
        if started.elapsed() >= config.reset_after {
            backoff = config.initial_backoff;
        }
        match status {
            Ok(status) => tracing::warn!(
                status = %describe(status),
                restart_in_ms = backoff.as_millis(),
                "the worker exited; restarting it"
            ),
            Err(err) => tracing::warn!(error = %err, "waiting for the worker failed"),
        }
        if pause(&mut stopped, backoff).await {
            return;
        }
        backoff = (backoff * 2).min(config.max_backoff);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(command: &str, dir: &std::path::Path) -> SupervisorConfig {
        SupervisorConfig {
            command: command.to_owned(),
            url: "http://127.0.0.1:1".to_owned(),
            token: SecretString::new("orrw_test_token".to_owned()),
            base_env: vec![
                ("PATH".into(), std::env::var_os("PATH").unwrap_or_default()),
                ("HOME".into(), dir.as_os_str().to_owned()),
                ("ORRERY_MASTER_KEY".into(), "master".into()),
                ("ORRERY_DATABASE_URL".into(), "postgres://secret".into()),
                ("ORRERY_WORKER_CONCURRENCY".into(), "2".into()),
                ("OPENROUTER_API_KEY".into(), "sk-or".into()),
                ("AWS_SECRET_ACCESS_KEY".into(), "aws".into()),
                ("GITHUB_TOKEN".into(), "gh".into()),
            ],
            stop_timeout: Duration::from_millis(500),
            initial_backoff: Duration::from_millis(50),
            max_backoff: Duration::from_millis(200),
            reset_after: Duration::from_secs(60),
        }
    }

    #[test]
    fn secrets_and_orrerys_settings_are_scrubbed() {
        for name in [
            "ORRERY_MASTER_KEY",
            "ORRERY_DATABASE_URL",
            "ORRERY_WORKER_COMMAND",
            "AWS_SECRET_ACCESS_KEY",
            "AWS_PROFILE",
            "DATABASE_URL",
            "OPENROUTER_API_KEY",
            "GITHUB_TOKEN",
            "MY_SECRET",
            "DB_PASSWORD",
            "SIGNING_KEY",
        ] {
            assert!(scrubbed(name), "{name}");
        }
        for name in [
            "PATH",
            "HOME",
            "ORRERY_WORKER_CONCURRENCY",
            "LANG",
            "UV_CACHE_DIR",
        ] {
            assert!(!scrubbed(name), "{name}");
        }
    }

    #[tokio::test]
    async fn the_worker_gets_its_url_and_token_and_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("runs");
        let command = format!(
            "env >> {}; echo --- >> {}; exit 3",
            out.display(),
            out.display()
        );
        let supervisor = Supervisor::start(config(&command, dir.path()));
        // It exits at once, so it is started again after each backoff.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let runs = std::fs::read_to_string(&out).unwrap_or_default();
            if runs.matches("---").count() >= 3 || Instant::now() > deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        supervisor.stop().await;
        let runs = std::fs::read_to_string(&out).unwrap();
        assert!(runs.matches("---").count() >= 3, "{runs}");
        let first = runs.split("---").next().unwrap();
        assert!(first.contains("ORRERY_WORKER_URL=http://127.0.0.1:1"));
        assert!(first.contains("ORRERY_WORKER_TOKEN=orrw_test_token"));
        assert!(first.contains("ORRERY_WORKER_CONCURRENCY=2"));
        // Half of the 500 ms stop timeout, in whole seconds.
        assert!(first.contains("ORRERY_WORKER_SHUTDOWN_GRACE_SECONDS=0"));
        for secret in ["master", "postgres://secret", "sk-or", "aws", "gh"] {
            assert!(!first.contains(&format!("={secret}\n")), "{secret} leaked");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_sends_sigterm_to_the_worker() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("term");
        let ready = dir.path().join("ready");
        let command = format!(
            "trap 'echo term > {}; exit 0' TERM; touch {}; while true; do sleep 0.05; done",
            out.display(),
            ready.display()
        );
        let supervisor = Supervisor::start(config(&command, dir.path()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        supervisor.stop().await;
        assert_eq!(std::fs::read_to_string(&out).unwrap().trim(), "term");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_worker_that_ignores_sigterm_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let ready = dir.path().join("ready");
        let command = format!(
            "trap '' TERM; touch {}; while true; do sleep 0.05; done",
            ready.display()
        );
        let supervisor = Supervisor::start(config(&command, dir.path()));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready.exists() && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let started = Instant::now();
        supervisor.stop().await;
        assert!(started.elapsed() < Duration::from_secs(3));
    }
}
