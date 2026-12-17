//! The browser driver, which runs the `agent-browser` command-line tool for each command.

use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::OnceCell;

const BINARY: &str = "agent-browser";
const INSTALL: &str = "npm i -g agent-browser && agent-browser install";
const MINIMUM_VERSION: (u64, u64) = (0, 38);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(60);
const PAGE_SCRIPT: &str = include_str!("page.js");
/// The page errors a daemon may hold before a test starts a new one, well below the 1,000 it keeps.
const MAX_EARLIER_ERRORS: usize = 500;

pub(super) type Failure = String;

/// The sessions whose browser this test process started, which later tests on the slot reuse.
static STARTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// One test's browser: a browser context of its own, in its slot's `agent-browser` daemon and
/// Chrome, which the tests on the slot share.
#[derive(Debug)]
pub(super) struct Driver {
    session: String,
    headed: bool,
    debug: bool,
    /// The page errors of earlier tests, which `agent-browser` can't clear.
    earlier_errors: AtomicUsize,
}

impl Driver {
    /// The driver for the browser of `slot`, which one test at a time uses.
    pub(super) fn new(slot: usize) -> Self {
        let debug = flag("BROWSER_DEBUG");

        Self {
            session: format!("laravel-{}-{slot}", std::process::id()),
            headed: debug || flag("BROWSER_HEADED"),
            debug,
            earlier_errors: AtomicUsize::new(0),
        }
    }

    /// Whether the browser stays open after a failure, as `BROWSER_DEBUG` asks.
    pub(super) const fn is_debug(&self) -> bool {
        self.debug
    }

    /// Give the test a fresh browser context: its own cookies, storage, and pages. The slot's
    /// first test starts its Chrome, and later ones open a context in it.
    pub(super) async fn launch(&self) -> Result<(), Failure> {
        if started().contains(&self.session) {
            // A daemon that stopped while idle, or a broken context, starts over...
            if self.fresh_context().await.is_ok() {
                return Ok(());
            }
            self.close();
        }

        self.run_within(&["open"], LAUNCH_TIMEOUT).await?;
        self.skip_earlier_errors().await?;
        started().push(self.session.clone());

        Ok(())
    }

    /// Open a new browser context, close the previous test's pages, and forget its console.
    async fn fresh_context(&self) -> Result<(), Failure> {
        let window = self.run(&["window", "new"]).await?;
        let current = window["tabId"].as_str().unwrap_or_default().to_owned();

        let list = self.run(&["tab", "list"]).await?;
        for tab in list["tabs"].as_array().into_iter().flatten() {
            let id = tab["tabId"].as_str().unwrap_or_default();
            if id != current {
                self.run(&["tab", "close", id]).await?;
            }
        }

        self.run(&["console", "--clear"]).await?;
        self.skip_earlier_errors().await
    }

    /// Leave out the page errors that the daemon already holds, which `errors --clear` doesn't clear.
    async fn skip_earlier_errors(&self) -> Result<(), Failure> {
        let earlier = self.run(&["errors"]).await?["errors"].as_array().map_or(0, Vec::len);
        if earlier > MAX_EARLIER_ERRORS {
            return Err(format!("the browser holds {earlier} earlier errors"));
        }
        self.earlier_errors.store(earlier, Ordering::Relaxed);

        Ok(())
    }

    /// Hand the browser back to the slot. `BROWSER_DEBUG` keeps no browser around, since its
    /// daemons never stop by themselves.
    pub(super) fn release(&self) {
        if self.debug {
            self.close();
        }
    }

    pub(super) async fn open(&self, url: &str) -> Result<(), Failure> {
        self.run(&["open", url]).await.map(drop)
    }

    pub(super) async fn back(&self) -> Result<(), Failure> {
        self.run(&["back"]).await.map(drop)
    }

    pub(super) async fn forward(&self) -> Result<(), Failure> {
        self.run(&["forward"]).await.map(drop)
    }

    pub(super) async fn reload(&self) -> Result<(), Failure> {
        self.run(&["reload"]).await.map(drop)
    }

    pub(super) async fn resize(&self, width: u32, height: u32) -> Result<(), Failure> {
        let (width, height) = (width.to_string(), height.to_string());

        self.run(&["set", "viewport", &width, &height]).await.map(drop)
    }

    /// Set a cookie for the pages of `origin`.
    pub(super) async fn set_cookie(&self, name: &str, value: &str, origin: &str) -> Result<(), Failure> {
        self.run(&["cookies", "set", name, value, "--url", origin])
            .await
            .map(drop)
    }

    pub(super) async fn click(&self, element: &str) -> Result<(), Failure> {
        self.run(&["click", element]).await.map(drop)
    }

    pub(super) async fn right_click(&self, element: &str) -> Result<(), Failure> {
        // `click` only presses the left button...
        let center = self.page("center", &json!([element])).await?;
        let (x, y) = (center[0].to_string(), center[1].to_string());

        self.run(&["mouse", "move", &x, &y]).await?;
        self.run(&["mouse", "down", "right"]).await?;
        self.run(&["mouse", "up", "right"]).await.map(drop)
    }

    pub(super) async fn fill(&self, element: &str, value: &str) -> Result<(), Failure> {
        // `agent-browser` would read a value that starts with `--` as one of its options...
        if value.starts_with("--") {
            return self.page("setValue", &json!([element, value])).await.map(drop);
        }

        self.run(&["fill", element, value]).await.map(drop)
    }

    /// Press a key on the focused element, such as `Enter`, `a`, or `Control+a`.
    pub(super) async fn press(&self, key: &str) -> Result<(), Failure> {
        self.run(&["press", key]).await.map(drop)
    }

    /// Type one character into the focused element.
    pub(super) async fn type_character(&self, character: char) -> Result<(), Failure> {
        let character = character.to_string();
        // `press` only types ASCII characters...
        let command: &[&str] = if character.is_ascii() {
            &["press", &character]
        } else {
            &["keyboard", "type", &character]
        };

        self.run(command).await.map(drop)
    }

    pub(super) async fn focus(&self, element: &str) -> Result<(), Failure> {
        self.run(&["focus", element]).await.map(drop)
    }

    pub(super) async fn select(&self, element: &str, options: &[String]) -> Result<(), Failure> {
        let mut args = vec!["select", element];
        args.extend(options.iter().map(String::as_str));

        self.run(&args).await.map(drop)
    }

    pub(super) async fn check(&self, element: &str) -> Result<(), Failure> {
        self.run(&["check", element]).await.map(drop)
    }

    pub(super) async fn uncheck(&self, element: &str) -> Result<(), Failure> {
        self.run(&["uncheck", element]).await.map(drop)
    }

    pub(super) async fn upload(&self, element: &str, path: &str) -> Result<(), Failure> {
        self.run(&["upload", element, path]).await.map(drop)
    }

    pub(super) async fn hover(&self, element: &str) -> Result<(), Failure> {
        self.run(&["hover", element]).await.map(drop)
    }

    pub(super) async fn drag(&self, from: &str, to: &str) -> Result<(), Failure> {
        self.run(&["drag", from, to]).await.map(drop)
    }

    /// The uncaught errors that the test's pages threw.
    pub(super) async fn javascript_errors(&self) -> Result<Vec<String>, Failure> {
        let data = self.run(&["errors"]).await?;
        let errors = data["errors"].as_array().cloned().unwrap_or_default();

        Ok(errors
            .iter()
            .skip(self.earlier_errors.load(Ordering::Relaxed))
            .map(|error| error["text"].as_str().unwrap_or_default().to_owned())
            .collect())
    }

    /// What the test's pages wrote to the console, each as `[type] text`.
    pub(super) async fn console_messages(&self) -> Result<Vec<String>, Failure> {
        self.console(|_| true).await
    }

    /// The errors that the test's pages wrote to the console.
    pub(super) async fn console_errors(&self) -> Result<Vec<String>, Failure> {
        self.console(|kind| kind == "error").await
    }

    async fn console(&self, shows: impl Fn(&str) -> bool) -> Result<Vec<String>, Failure> {
        let data = self.run(&["console"]).await?;
        let messages = data["messages"].as_array().cloned().unwrap_or_default();

        Ok(messages
            .iter()
            .filter_map(|message| {
                let kind = message["type"].as_str().unwrap_or("log");
                let text = message["text"].as_str().unwrap_or_default();

                shows(kind).then(|| format!("[{kind}] {text}"))
            })
            .collect())
    }

    pub(super) async fn screenshot(&self, path: &Path) -> Result<(), Failure> {
        self.run(&["screenshot", &path.display().to_string()]).await.map(drop)
    }

    /// The page's accessibility tree.
    pub(super) async fn snapshot(&self) -> Result<String, Failure> {
        let data = self.run(&["snapshot"]).await?;

        Ok(data["snapshot"].as_str().unwrap_or_default().to_owned())
    }

    /// Run one of `page.js`'s operations.
    pub(super) async fn page(&self, operation: &str, args: &Value) -> Result<Value, Failure> {
        let script = format!("({PAGE_SCRIPT})({}, {args})", Value::from(operation));
        let reply = self.eval(&script).await?;

        match reply.get("ok") {
            Some(value) => Ok(value.clone()),
            None => Err(reply["fail"].as_str().unwrap_or("the page gave no reason").to_owned()),
        }
    }

    /// Evaluate JavaScript in the page, awaiting a promise.
    pub(super) async fn eval(&self, script: &str) -> Result<Value, Failure> {
        let encoded = base64::engine::general_purpose::STANDARD.encode(script);
        let data = self.run(&["eval", "-b", &encoded]).await?;

        Ok(data["result"].clone())
    }

    /// Close the browser. It's blocking, since the test's runtime may already be gone.
    pub(super) fn close(&self) {
        started().retain(|session| *session != self.session);

        // Other options would make `agent-browser` restart the daemon before closing it...
        let _ = std::process::Command::new(BINARY)
            .args(["--session", &self.session, "close"])
            .envs(self.options())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }

    /// Run one command, such as `["click", "#save"]`, and return its `data`.
    async fn run(&self, args: &[&str]) -> Result<Value, Failure> {
        self.run_within(args, COMMAND_TIMEOUT).await
    }

    async fn run_within(&self, args: &[&str], limit: Duration) -> Result<Value, Failure> {
        let mut command = Command::new(BINARY);
        command
            .args(["--session", &self.session, "--json"])
            .args(args)
            .envs(self.options())
            .stdin(Stdio::null())
            .kill_on_drop(true);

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
            json!({ "success": false, "error": stderr })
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
}

impl Driver {
    /// The daemon's options, which every command must repeat.
    fn options(&self) -> [(&'static str, &'static str); 2] {
        [
            // The daemons a test process leaves behind stop by themselves...
            ("AGENT_BROWSER_IDLE_TIMEOUT_MS", if self.debug { "0" } else { "120000" }),
            ("AGENT_BROWSER_HEADED", if self.headed { "true" } else { "false" }),
        ]
    }
}

fn started() -> std::sync::MutexGuard<'static, Vec<String>> {
    STARTED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1"))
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
                found >= MINIMUM_VERSION,
                "browser tests need `{BINARY}` {}.{} or newer, but `{}` is installed. Update it with `{INSTALL}`",
                MINIMUM_VERSION.0,
                MINIMUM_VERSION.1,
                stdout.trim(),
            );
        })
        .await;
}
