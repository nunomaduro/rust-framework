//! The browser driver, which runs the `agent-browser` command-line tool for each command.

use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use serde_json::Value;
use tokio::process::Command;
use tokio::sync::OnceCell;
use tokio::time::Instant;

const BINARY: &str = "agent-browser";
const INSTALL: &str = "npm i -g agent-browser && agent-browser install";
const OLDEST: (u64, u64) = (0, 38);
const GRACE: Duration = Duration::from_secs(10);
const LAUNCH: Duration = Duration::from_secs(60);
const PAGE: &str = include_str!("page.js");

/// One test's browser: an `agent-browser` daemon and its Chrome.
#[derive(Debug)]
pub(super) struct Session {
    name: String,
    headed: bool,
    debug: bool,
}

pub(super) type Failure = String;

impl Session {
    pub(super) fn new(headed: bool, debug: bool) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);

        Self {
            name: format!(
                "laravel-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ),
            headed,
            debug,
        }
    }

    pub(super) async fn launch(&self) -> Result<(), Failure> {
        check_version().await;
        self.run(&["open"], Instant::now() + LAUNCH).await.map(drop)
    }

    /// Run one command, such as `["click", "#save"]`, and return its `data`.
    pub(super) async fn run(&self, args: &[&str], deadline: Instant) -> Result<Value, Failure> {
        let mut command = Command::new(BINARY);
        command
            .args(["--session", &self.name, "--json"])
            .args(args)
            // A daemon left behind by a killed test process stops by itself...
            .env("AGENT_BROWSER_IDLE_TIMEOUT_MS", if self.debug { "0" } else { "120000" })
            .env("AGENT_BROWSER_HEADED", if self.headed { "true" } else { "false" })
            .stdin(Stdio::null())
            .kill_on_drop(true);

        let limit = deadline.saturating_duration_since(Instant::now()) + GRACE;
        let output = match tokio::time::timeout(limit, command.output()).await {
            Ok(Ok(output)) => output,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => not_installed(),
            Ok(Err(error)) => return Err(format!("`{BINARY}` couldn't run: {error}")),
            Err(_) => return Err(format!("`{BINARY} {}` didn't finish within {limit:?}", args[0])),
        };

        let reply: Value = serde_json::from_slice(&output.stdout).unwrap_or_else(|_| {
            let mut stderr = String::from_utf8_lossy(&output.stderr).trim().to_owned();
            if stderr.is_empty() {
                stderr = String::from_utf8_lossy(&output.stdout).trim().to_owned();
            }
            serde_json::json!({ "success": false, "error": stderr })
        });

        if reply["success"] == Value::Bool(true) {
            Ok(reply["data"].clone())
        } else {
            Err(reply["error"]
                .as_str()
                .unwrap_or("the browser gave no reason")
                .to_owned())
        }
    }

    /// Run one of `page.js`'s operations.
    pub(super) async fn page(&self, operation: &str, args: Value, deadline: Instant) -> Result<Value, Failure> {
        let script = format!("({PAGE})({}, {args})", Value::from(operation));
        self.eval(&script, deadline)
            .await
            .and_then(|reply| match reply.get("ok") {
                Some(value) => Ok(value.clone()),
                None => Err(reply["fail"].as_str().unwrap_or("the page gave no reason").to_owned()),
            })
    }

    /// Evaluate JavaScript in the page, awaiting a promise.
    pub(super) async fn eval(&self, script: &str, deadline: Instant) -> Result<Value, Failure> {
        let encoded = base64::engine::general_purpose::STANDARD.encode(script);
        let data = self.run(&["eval", "-b", &encoded], deadline).await?;

        Ok(data["result"].clone())
    }

    /// Close the browser. It's blocking, since the test's runtime may already be gone.
    pub(super) fn close(&self) {
        let _ = std::process::Command::new(BINARY)
            .args(["--session", &self.name, "close"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn not_installed() -> ! {
    panic!(
        "browser tests need `{BINARY}`, which isn't installed or isn't on the `PATH`. Install it and Chrome with `{INSTALL}`"
    )
}

/// Check once that `agent-browser` is installed and new enough.
pub(super) async fn check_version() {
    static CHECKED: OnceCell<()> = OnceCell::const_new();

    CHECKED
        .get_or_init(|| async {
            let output = match Command::new(BINARY)
                .arg("--version")
                .stdin(Stdio::null())
                .output()
                .await
            {
                Ok(output) => output,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => not_installed(),
                Err(error) => panic!("`{BINARY} --version` couldn't run: {error}"),
            };
            let stdout = String::from_utf8_lossy(&output.stdout);
            let version = stdout.split_whitespace().last().unwrap_or_default();
            let mut parts = version.split('.').map(|part| part.parse::<u64>().unwrap_or(0));
            let found = (parts.next().unwrap_or(0), parts.next().unwrap_or(0));

            assert!(
                found >= OLDEST,
                "browser tests need `{BINARY}` {}.{} or newer, but `{}` is installed. Update it with `{INSTALL}`",
                OLDEST.0,
                OLDEST.1,
                stdout.trim(),
            );
        })
        .await;
}
