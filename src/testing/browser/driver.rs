//! The browser driver, which runs the `agent-browser` command-line tool for each command.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::sync::OnceCell;

const BINARY: &str = "agent-browser";
// `docs/testing.md` and the CI workflow name these versions too...
const AGENT_BROWSER_VERSION: &str = "0.45.1";
const HEADLESS_SHELL_VERSION: &str = "159.0.8154.112";
const PUPPETEER_BROWSERS_VERSION: &str = "3.3.3";
const AGENT_BROWSER_MINIMUM: &str = "0.45.1";
const HEADLESS_SHELL_MINIMUM: &str = "159";
const BROWSERS: &str = ".agent-browser/browsers";
const IGNORED_SETTINGS: [&str; 6] = [
    "AGENT_BROWSER_AUTO_CONNECT",
    "AGENT_BROWSER_PROFILE",
    "AGENT_BROWSER_PROVIDER",
    "AGENT_BROWSER_RESTORE",
    "AGENT_BROWSER_SESSION_NAME",
    "AGENT_BROWSER_STATE",
];
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(60);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
// Headless Chrome reports no mouse, so `@media (hover: hover)` and `(pointer: fine)` wouldn't match...
const MOUSE_SETTINGS: &str =
    "--blink-settings=primaryHoverType=2,availableHoverTypes=2,primaryPointerType=4,availablePointerTypes=4";
const PAGE_SCRIPT: &str = include_str!("page.js");
const MAX_EARLIER_ERRORS: usize = 500;
const VIEWPORT: (u32, u32) = (1280, 720);

pub(super) type Failure = String;

#[derive(Debug)]
pub(super) struct Dialog {
    pub(super) kind: String,
    pub(super) message: String,
    pub(super) default: String,
}

impl Dialog {
    pub(super) fn is_prompt(&self) -> bool {
        self.kind == "prompt"
    }
}

pub(super) fn blocked_by_dialog(failure: &str) -> Option<Failure> {
    let (refusal, _) = failure.split_once(". Resolve it with")?;

    refusal.contains("dialog is blocking the page").then(|| {
        format!(
            "{refusal}. Answer it with `accept_dialog()` or `dismiss_dialog()`, or `accept_prompt(text)` for a prompt"
        )
    })
}

fn active(active: bool) -> String {
    format!("{{ if (window.__laravelBrowser) window.__laravelBrowser.active = {active}; }}")
}

static STARTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// One visit's browser context, in an `agent-browser` daemon and Chrome that later visits reuse.
///
/// Visits open at the same time each have a daemon, since `agent-browser` loses the console
/// messages and errors of a background tab, and hangs on one with a dialog open.
#[derive(Debug)]
pub(super) struct Driver {
    session: String,
    headless_shell: Option<&'static str>,
    debug: bool,
    earlier_errors: AtomicUsize,
    frame: Mutex<Option<String>>,
}

impl Driver {
    pub(super) fn new(slot: usize, session: usize, headless_shell: Option<&'static str>) -> Self {
        let first = format!("laravel-{}-{slot}", std::process::id());

        Self {
            session: if session == 1 {
                first
            } else {
                format!("{first}-{session}")
            },
            headless_shell,
            debug: flag("BROWSER_DEBUG"),
            earlier_errors: AtomicUsize::new(0),
            frame: Mutex::new(None),
        }
    }

    pub(super) const fn is_debug(&self) -> bool {
        self.debug
    }

    pub(super) async fn launch(&self) -> Result<(), Failure> {
        if started().contains(&self.session) {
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

    async fn fresh_context(&self) -> Result<(), Failure> {
        let window = self.run(&["window", "new"]).await?;
        let current = window["tabId"].as_str().unwrap_or_default().to_owned();

        for id in self.tabs().await? {
            if id != current {
                self.run(&["tab", "close", &id]).await?;
            }
        }

        // A new window keeps the size that the last visit gave its own...
        self.resize(VIEWPORT.0, VIEWPORT.1).await?;
        self.run(&["console", "--clear"]).await?;
        self.skip_earlier_errors().await
    }

    async fn skip_earlier_errors(&self) -> Result<(), Failure> {
        let earlier = self.run(&["errors"]).await?["errors"].as_array().map_or(0, Vec::len);
        if earlier > MAX_EARLIER_ERRORS {
            return Err(format!("the browser holds {earlier} earlier errors"));
        }

        self.earlier_errors.store(earlier, Ordering::Relaxed);

        Ok(())
    }

    pub(super) fn release(&self) {
        if self.debug {
            self.close();
        }
    }

    pub(super) async fn open(&self, url: &str) -> Result<(), Failure> {
        self.run(&["open", url]).await.map(drop)
    }

    pub(super) async fn reload(&self) -> Result<(), Failure> {
        self.run(&["reload"]).await.map(drop)
    }

    pub(super) async fn dialog(&self) -> Result<Option<Dialog>, Failure> {
        let status = self.run(&["dialog", "status"]).await?;
        if status["hasDialog"] != Value::Bool(true) {
            return Ok(None);
        }

        let text = |key: &str| status[key].as_str().unwrap_or_default().to_owned();

        Ok(Some(Dialog {
            kind: text("type"),
            message: text("message"),
            default: text("defaultPrompt"),
        }))
    }

    pub(super) async fn answer_dialog(&self, accept: bool, text: Option<&str>) -> Result<(), Failure> {
        let mut args = vec!["dialog", if accept { "accept" } else { "dismiss" }];
        args.extend(text);

        self.run(&args).await.map(drop)
    }

    pub(super) fn frame(&self) -> Option<String> {
        self.frame.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    pub(super) async fn enter_frame(&self, frame: &str) -> Result<(), Failure> {
        self.run(&["frame", frame]).await?;
        *self.frame.lock().unwrap_or_else(PoisonError::into_inner) = Some(frame.to_owned());

        Ok(())
    }

    pub(super) async fn leave_frame(&self) -> Result<(), Failure> {
        *self.frame.lock().unwrap_or_else(PoisonError::into_inner) = None;

        self.run(&["frame", "main"]).await.map(drop)
    }

    pub(super) async fn tabs(&self) -> Result<Vec<String>, Failure> {
        let list = self.run(&["tab", "list"]).await?;

        Ok(list["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|tab| tab["tabId"].as_str().unwrap_or_default().to_owned())
            .collect())
    }

    pub(super) async fn switch_tab(&self, id: &str) -> Result<(), Failure> {
        // A tab with an open dialog answers no script, which is fine since the test leaves it...
        let _ = self.eval(&active(false)).await;
        self.run(&["tab", id]).await?;

        self.eval(&active(true)).await.map(drop)
    }

    pub(super) async fn resize(&self, width: u32, height: u32) -> Result<(), Failure> {
        let (width, height) = (width.to_string(), height.to_string());

        self.run(&["set", "viewport", &width, &height]).await.map(drop)
    }

    pub(super) async fn set_cookie(&self, name: &str, value: &str, origin: &str) -> Result<(), Failure> {
        self.run(&["cookies", "set", name, value, "--url", origin])
            .await
            .map(drop)
    }

    pub(super) async fn set_hidden_cookie(&self, name: &str, value: &str, origin: &str) -> Result<(), Failure> {
        self.run(&["cookies", "set", name, value, "--url", origin, "--http-only"])
            .await
            .map(drop)
    }

    pub(super) async fn click(&self, element: &str) -> Result<(), Failure> {
        let aim = self.page("aim", &json!([element, false])).await?;
        match aim.as_array() {
            Some(point) => self.click_at(&point[0], &point[1], "left").await,
            None => self.run(&["click", element]).await.map(drop),
        }
    }

    pub(super) async fn right_click(&self, element: &str) -> Result<(), Failure> {
        let aim = self.page("aim", &json!([element, true])).await?;

        self.click_at(&aim[0], &aim[1], "right").await
    }

    async fn click_at(&self, x: &Value, y: &Value, button: &str) -> Result<(), Failure> {
        let (x, y) = (x.to_string(), y.to_string());

        self.run(&["mouse", "move", &x, &y]).await?;
        self.run(&["mouse", "down", button]).await?;
        self.run(&["mouse", "up", button]).await.map(drop)
    }

    pub(super) async fn fill(&self, element: &str, value: &str) -> Result<(), Failure> {
        self.run(&["fill", element, value]).await.map(drop)
    }

    pub(super) async fn press(&self, key: &str) -> Result<(), Failure> {
        // `agent-browser press` ignores a character outside ASCII...
        let command: &[&str] = if key.is_ascii() {
            &["press", key]
        } else {
            &["keyboard", "type", key]
        };

        self.run(command).await.map(drop)
    }

    pub(super) async fn type_character(&self, character: char) -> Result<(), Failure> {
        self.press(character.encode_utf8(&mut [0; 4])).await
    }

    /// `agent-browser` finds elements in the document only, never in a shadow root.
    async fn is_in_shadow_root(&self, element: &str) -> Result<bool, Failure> {
        Ok(self.page("isInShadowRoot", &json!([element])).await? == Value::Bool(true))
    }

    pub(super) async fn select(&self, element: &str, options: &[String]) -> Result<(), Failure> {
        // `agent-browser select` picks disabled options...
        if self.page("select", &json!([element, options])).await? == Value::Bool(true) {
            return Ok(());
        }

        let mut args = vec!["select", element];
        args.extend(options.iter().map(String::as_str));

        self.run(&args).await.map(drop)
    }

    pub(super) async fn check(&self, element: &str) -> Result<(), Failure> {
        self.set_checked(element, true).await
    }

    pub(super) async fn uncheck(&self, element: &str) -> Result<(), Failure> {
        self.set_checked(element, false).await
    }

    async fn set_checked(&self, element: &str, checked: bool) -> Result<(), Failure> {
        if !self.is_in_shadow_root(element).await? {
            let command = if checked { "check" } else { "uncheck" };

            return self.run(&[command, element]).await.map(drop);
        }
        if self.page("isChecked", &json!([element])).await? == Value::Bool(checked) {
            return Ok(());
        }

        self.click(element).await
    }

    pub(super) async fn upload(&self, element: &str, paths: &[String]) -> Result<(), Failure> {
        if self.is_in_shadow_root(element).await? {
            return Err("`attach` can't reach a file input inside a shadow root".to_owned());
        }

        let mut args = vec!["upload", element];
        args.extend(paths.iter().map(String::as_str));

        self.run(&args).await.map(drop)
    }

    pub(super) async fn hover(&self, element: &str) -> Result<(), Failure> {
        if self.is_in_shadow_root(element).await? {
            let aim = self.page("aim", &json!([element, true])).await?;

            return self
                .run(&["mouse", "move", &aim[0].to_string(), &aim[1].to_string()])
                .await
                .map(drop);
        }

        self.run(&["hover", element]).await.map(drop)
    }

    pub(super) async fn drag(&self, from: &str, to: &str) -> Result<(), Failure> {
        if self.frame().is_some() {
            return Err(
                "`drag` can't reach inside a frame: `agent-browser drag` misses where the frame's content starts"
                    .to_owned(),
            );
        }

        if self.is_in_shadow_root(from).await? || self.is_in_shadow_root(to).await? {
            return Err("`drag` can't reach inside a shadow root".to_owned());
        }

        self.run(&["drag", from, to]).await.map(drop)
    }

    pub(super) async fn javascript_errors(&self) -> Result<Vec<String>, Failure> {
        let data = self.run(&["errors"]).await?;

        Ok(data["errors"]
            .as_array()
            .into_iter()
            .flatten()
            .skip(self.earlier_errors.load(Ordering::Relaxed))
            .map(|error| error["text"].as_str().unwrap_or_default().to_owned())
            .collect())
    }

    pub(super) async fn console_messages(&self) -> Result<Vec<String>, Failure> {
        let data = self.run(&["console"]).await?;

        Ok(data["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|message| {
                let kind = message["type"].as_str().unwrap_or("log");
                let text = message["text"].as_str().unwrap_or_default();

                format!("[{kind}] {text}")
            })
            .collect())
    }

    pub(super) async fn screenshot(&self, path: &Path) -> Result<(), Failure> {
        self.run(&["screenshot", "--full", &path.display().to_string()])
            .await
            .map(drop)
    }

    pub(super) async fn snapshot(&self) -> Result<String, Failure> {
        let data = self.run(&["snapshot"]).await?;

        Ok(data["snapshot"].as_str().unwrap_or_default().to_owned())
    }

    pub(super) async fn page(&self, operation: &str, args: &Value) -> Result<Value, Failure> {
        let script = format!("({PAGE_SCRIPT})({}, {args})", Value::from(operation));
        let mut reply = self.eval(&script).await?;
        while reply["closing"] == Value::Bool(true) {
            self.run(&["tab", "close"]).await?;
            reply = self.eval(&script).await?;
        }

        match reply.get("ok") {
            Some(value) => Ok(value.clone()),
            None => Err(reply["fail"].as_str().unwrap_or("the page gave no reason").to_owned()),
        }
    }

    pub(super) async fn is_download(&self, url: &str, since: f64) -> Result<bool, Failure> {
        let requests = self
            .run(&["network", "requests", "--type", "document", "--filter", url])
            .await?;

        Ok(requests["requests"].as_array().into_iter().flatten().any(|request| {
            request["url"] == url
                && request["timestamp"]
                    .as_f64()
                    .is_some_and(|timestamp| timestamp >= since)
                && is_attachment(&request["responseHeaders"])
        }))
    }

    /// Run a test's script, as an expression or, when it isn't one, as statements.
    pub(super) async fn script(&self, source: &str) -> Result<Value, Failure> {
        let source = source.trim();
        if source == "return" || source.starts_with("return ") {
            return self.eval(&format!("(async () => {{ {source}\n}})()")).await;
        }

        // A syntax error that the script throws as it runs is renamed, so the other one means that nothing ran...
        let expression = format!(
            "(async () => {{
                try {{
                    const value = ({}\n);
                    return await (typeof value === 'function' ? value() : value);
                }} catch (error) {{
                    throw error instanceof SyntaxError ? new Error(String(error)) : error;
                }}
            }})()",
            source.trim_end_matches(';')
        );

        match self.eval(&expression).await {
            Err(failure) if failure.starts_with("Evaluation error: SyntaxError") => {
                self.eval(&format!("{{ {source}\n}}")).await
            }
            result => result,
        }
    }

    pub(super) async fn eval(&self, script: &str) -> Result<Value, Failure> {
        let encoded = base64::engine::general_purpose::STANDARD.encode(script);
        let data = self.run(&["eval", "-b", &encoded]).await?;

        Ok(data["result"].clone())
    }

    /// Blocks, since the test's runtime may already be gone.
    pub(super) fn close(&self) {
        started().retain(|session| *session != self.session);

        let _ = self
            .command()
            .arg("close")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        // The daemon answers for a moment after `close`, and a command it answers then fails...
        let closed = std::time::Instant::now();
        while closed.elapsed() < CLOSE_TIMEOUT && self.is_running() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn is_running(&self) -> bool {
        let Ok(output) = self.command().args(["session", "list", "--json"]).output() else {
            return false;
        };
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();

        reply["data"]["sessions"]
            .as_array()
            .is_some_and(|sessions| sessions.iter().any(|session| *session == self.session.as_str()))
    }

    async fn run(&self, args: &[&str]) -> Result<Value, Failure> {
        self.run_within(args, COMMAND_TIMEOUT).await
    }

    async fn run_within(&self, args: &[&str], limit: Duration) -> Result<Value, Failure> {
        // A batch reads the command from stdin, where `agent-browser` can't take a value for an option...
        let batch = json!([args]).to_string();
        let mut command = Command::from(self.command());
        command
            .args(["--json", "batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let run = async {
            let mut child = command.spawn()?;
            if let Some(mut input) = child.stdin.take() {
                let _ = input.write_all(batch.as_bytes()).await;
            }

            child.wait_with_output().await
        };
        let output = match tokio::time::timeout(limit, run).await {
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
        let reply = reply.get(0).unwrap_or(&reply);

        if reply["success"] == Value::Bool(true) {
            Ok(reply["result"].clone())
        } else {
            Err(reply["error"]
                .as_str()
                .unwrap_or("the browser gave no reason")
                .to_owned())
        }
    }

    fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(BINARY);
        // Every command repeats the daemon's options, since different ones would restart it...
        command
            .args(["--session", &self.session])
            .envs(self.options())
            .stdin(Stdio::null());
        for setting in IGNORED_SETTINGS {
            command.env_remove(setting);
        }

        command
    }

    fn options(&self) -> Vec<(&'static str, String)> {
        let mut options = vec![
            (
                "AGENT_BROWSER_IDLE_TIMEOUT_MS",
                if self.debug { "0" } else { "120000" }.into(),
            ),
            (
                "AGENT_BROWSER_HEADED",
                if self.headless_shell.is_none() { "true" } else { "false" }.into(),
            ),
            ("AGENT_BROWSER_CONFIG", configuration().into()),
        ];
        if let Some(shell) = self.headless_shell {
            options.push(("AGENT_BROWSER_EXECUTABLE_PATH", shell.into()));

            let args = std::env::var("AGENT_BROWSER_ARGS").unwrap_or_default();
            options.push(("AGENT_BROWSER_ARGS", format!("{args}\n{MOUSE_SETTINGS}")));
        }

        options
    }
}

fn is_attachment(headers: &Value) -> bool {
    headers.as_object().into_iter().flatten().any(|(name, value)| {
        name.eq_ignore_ascii_case("content-disposition")
            && value
                .as_str()
                .is_some_and(|value| value.trim_start().to_ascii_lowercase().starts_with("attachment"))
    })
}

/// An empty configuration, which keeps `agent-browser` from reading the user's and the project's.
fn configuration() -> &'static str {
    static CONFIGURATION: OnceLock<String> = OnceLock::new();

    CONFIGURATION.get_or_init(|| {
        let path = super::directory().join("agent-browser.json");

        if !std::fs::read(&path).is_ok_and(|contents| contents == b"{}") {
            // Renamed into place, so another test process never reads a half-written file...
            let draft = path.with_extension(format!("{}.tmp", std::process::id()));
            std::fs::write(&draft, "{}")
                .and_then(|()| std::fs::rename(&draft, &path))
                .unwrap_or_else(|error| {
                    panic!(
                        "the browser tests' configuration `{}` couldn't be written: {error}",
                        path.display()
                    )
                });
        }

        path.display().to_string()
    })
}

fn started() -> std::sync::MutexGuard<'static, Vec<String>> {
    STARTED.lock().unwrap_or_else(PoisonError::into_inner)
}

fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1"))
}

fn install() -> String {
    format!(
        "npm i -g {BINARY}@{AGENT_BROWSER_VERSION} && npx @puppeteer/browsers@{PUPPETEER_BROWSERS_VERSION} install chrome-headless-shell@{HEADLESS_SHELL_VERSION} --path ~/{BROWSERS}"
    )
}

fn not_installed() -> ! {
    panic!(
        "browser tests need `{BINARY}`, which isn't installed or isn't on the `PATH`. Install it and Chrome headless shell with `{}`",
        install()
    )
}

/// The headless shell, once the tools are known to be installed and new enough. A headed browser
/// has none, since a headless shell can't show a window.
pub(super) async fn check_requirements() -> Option<&'static str> {
    static HEADLESS_SHELL: OnceCell<Option<String>> = OnceCell::const_new();

    HEADLESS_SHELL
        .get_or_init(|| async {
            let agent_browser = match version_of(Path::new(BINARY)).await {
                Ok(version) => version,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => not_installed(),
                Err(error) => panic!("`{BINARY} --version` couldn't run: {error}"),
            };
            assert!(
                is_at_least(&agent_browser, AGENT_BROWSER_MINIMUM),
                "browser tests need `{BINARY}` {AGENT_BROWSER_MINIMUM} or newer, but `{agent_browser}` is installed. Update it with `{}`",
                install()
            );

            if flag("BROWSER_DEBUG") || flag("BROWSER_HEADED") {
                return None;
            }

            let Some(shell) = headless_shell() else {
                panic!(
                    "browser tests need Chrome headless shell, which isn't installed in `~/{BROWSERS}/chrome-headless-shell`. Install it with `{}`, or set `BROWSER_EXECUTABLE_PATH` to one",
                    install()
                )
            };
            let found = version_of(&shell).await.unwrap_or_else(|error| {
                panic!("Chrome headless shell `{}` couldn't run: {error}", shell.display())
            });
            assert!(
                is_at_least(&found, HEADLESS_SHELL_MINIMUM),
                "browser tests need Chrome headless shell {HEADLESS_SHELL_MINIMUM} or newer, but `{}` is `{found}`. Install a newer one with `{}`, or set `BROWSER_EXECUTABLE_PATH` to one",
                shell.display(),
                install()
            );

            Some(shell.display().to_string())
        })
        .await
        .as_deref()
}

/// The one in `BROWSER_EXECUTABLE_PATH`, or the newest one that the install command installed, in
/// `<platform>-<version>/chrome-headless-shell-<platform>/`.
fn headless_shell() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("BROWSER_EXECUTABLE_PATH").filter(|path| !path.is_empty()) {
        return Some(path.into());
    }

    let binary = if cfg!(windows) {
        "chrome-headless-shell.exe"
    } else {
        "chrome-headless-shell"
    };

    std::fs::read_dir(std::env::home_dir()?.join(BROWSERS).join("chrome-headless-shell"))
        .ok()?
        .flatten()
        .filter_map(|install| {
            let name = install.file_name().to_string_lossy().into_owned();
            let version = parse_version(name.rsplit('-').next()?);
            let shell = std::fs::read_dir(install.path())
                .ok()?
                .flatten()
                .map(|platform| platform.path().join(binary))
                .find(|shell| shell.is_file())?;

            Some((version, shell))
        })
        .max_by(|(a, _), (b, _)| a.cmp(b))
        .map(|(_, shell)| shell)
}

async fn version_of(program: &Path) -> std::io::Result<String> {
    let output = Command::new(program)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .await?;
    let stdout = String::from_utf8_lossy(&output.stdout);

    Ok(stdout.split_whitespace().last().unwrap_or_default().to_owned())
}

fn is_at_least(version: &str, minimum: &str) -> bool {
    parse_version(version) >= parse_version(minimum)
}

fn parse_version(version: &str) -> Vec<u64> {
    version.split('.').map(|part| part.parse().unwrap_or(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_is_at_least_a_minimum_it_equals_or_exceeds() {
        assert!(is_at_least("0.45.1", "0.45.1"));
        assert!(is_at_least("0.45.2", "0.45.1"));
        assert!(is_at_least("0.100.0", "0.45.1"));
        assert!(is_at_least("159.0.8154.112", "159"));
        assert!(is_at_least("160.0.1.2", "159"));
    }

    #[test]
    fn a_version_below_the_minimum_is_not_at_least_it() {
        assert!(!is_at_least("0.9.9", "0.45.1"));
        assert!(!is_at_least("0.45", "0.45.1"));
        assert!(!is_at_least("0.44.12", "0.45.1"));
        assert!(!is_at_least("158.9.9999.999", "159"));
        assert!(!is_at_least("", "159"));
    }

    #[test]
    fn the_tested_versions_are_at_least_the_minimums() {
        assert!(is_at_least(AGENT_BROWSER_VERSION, AGENT_BROWSER_MINIMUM));
        assert!(is_at_least(HEADLESS_SHELL_VERSION, HEADLESS_SHELL_MINIMUM));
    }
}
