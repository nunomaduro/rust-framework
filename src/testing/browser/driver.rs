//! The browser driver, which runs the `agent-browser` command-line tool for each command.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;
use tokio::sync::OnceCell;
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

const BINARY: &str = "agent-browser";
// The install command installs these versions, which `docs/browser-testing.md` and `.github/workflows/ci.yml` name too...
const AGENT_BROWSER_VERSION: &str = "0.38.1";
const HEADLESS_SHELL_VERSION: &str = "159.0.8154.112";
const PUPPETEER_BROWSERS_VERSION: &str = "3.3.3";
// A test fails when a tool is older than its minimum, which `docs/browser-testing.md` names too...
const AGENT_BROWSER_MINIMUM: &str = "0.38";
const HEADLESS_SHELL_MINIMUM: &str = "159";
/// Where the install command puts browsers, below the home directory.
const BROWSERS: &str = ".agent-browser/browsers";
/// The user's own `agent-browser` settings that would run a test in another browser, or restore its
/// cookies and storage.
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
/// How long `close` waits for the daemon to exit.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(5);
const PAGE_SCRIPT: &str = include_str!("page.js");
/// The page errors a daemon may hold before a test starts a new one, well below the 1,000 it keeps.
const MAX_EARLIER_ERRORS: usize = 500;

pub(super) type Failure = String;

/// A JavaScript `confirm` or `prompt` dialog. `agent-browser` dismisses an `alert` by itself.
#[derive(Debug)]
pub(super) struct Dialog {
    pub(super) kind: String,
    pub(super) message: String,
    /// The text a prompt starts with.
    pub(super) default: String,
}

/// The failure in the test's terms when `failure` is `agent-browser` refusing a command because a
/// dialog blocks the page, which no retry gets past.
pub(super) fn blocked_by_dialog(failure: &str) -> Option<Failure> {
    let (refusal, _) = failure.split_once(". Resolve it with")?;

    refusal.contains("dialog is blocking the page").then(|| {
        format!("{refusal}. Answer it with `accept_dialog()` or `dismiss_dialog()`, after `type_in_dialog(text)` for a prompt")
    })
}

/// A script that tells the page whether the test is in its tab, for `page.js`.
fn active(active: bool) -> String {
    format!("{{ if (window.__laravelBrowser) window.__laravelBrowser.active = {active}; }}")
}

/// A file the browser saved, with the name it gave it.
pub(super) struct Saved {
    pub(super) name: String,
    pub(super) contents: Vec<u8>,
}

/// The browser's downloads in the test's tab, through the Chrome DevTools Protocol. `agent-browser`
/// only allows downloads in the browser's first context, and each test has a context of its own.
pub(super) struct Downloads {
    socket: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    calls: u64,
    context: String,
    directory: PathBuf,
}

impl Downloads {
    /// Call a DevTools method and return its result.
    async fn call(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        self.calls += 1;
        let id = self.calls;
        let request = json!({ "id": id, "method": method, "params": params }).to_string();
        self.socket
            .send(Message::Text(request.into()))
            .await
            .map_err(|error| format!("the browser's DevTools connection failed: {error}"))?;

        loop {
            let reply = self.receive().await?;
            if reply["id"] == id {
                return match reply.get("error") {
                    Some(error) => Err(format!("the browser refused `{method}`: {error}")),
                    None => Ok(reply["result"].clone()),
                };
            }
        }
    }

    async fn receive(&mut self) -> Result<Value, Failure> {
        loop {
            match self.socket.next().await {
                Some(Ok(Message::Text(text))) => return Ok(serde_json::from_str(&text).unwrap_or_default()),
                Some(Ok(_)) => {}
                Some(Err(error)) => return Err(format!("the browser's DevTools connection failed: {error}")),
                None => return Err("the browser closed its DevTools connection".to_owned()),
            }
        }
    }

    /// Wait for the download that starts before `deadline`, and for the browser to finish saving it.
    pub(super) async fn saved(mut self, deadline: Instant) -> Result<Saved, Failure> {
        let saved = self.wait(deadline).await;
        // Later downloads in the test's tab go back to being refused...
        let context = self.context.clone();
        let _ = self
            .call(
                "Browser.setDownloadBehavior",
                json!({ "behavior": "default", "browserContextId": context }),
            )
            .await;

        saved
    }

    async fn wait(&mut self, deadline: Instant) -> Result<Saved, Failure> {
        let mut started: Option<(String, String)> = None;
        let mut deadline = deadline;
        loop {
            let Ok(event) = tokio::time::timeout_at(deadline, self.receive()).await else {
                return Err(match started {
                    Some((_, name)) => format!("the download of `{name}` didn't finish"),
                    None => "expected a download to start, but none did".to_owned(),
                });
            };
            let event = event?;
            let params = &event["params"];
            match (event["method"].as_str(), &started) {
                (Some("Browser.downloadWillBegin"), None) => {
                    let text = |key: &str| params[key].as_str().unwrap_or_default().to_owned();
                    started = Some((text("guid"), text("suggestedFilename")));
                    // A large file takes longer to save than a step waits for its element...
                    deadline = Instant::now() + super::DOWNLOAD_TIMEOUT;
                }
                (Some("Browser.downloadProgress"), Some((guid, name))) if params["guid"] == guid.as_str() => {
                    match params["state"].as_str() {
                        Some("completed") => {
                            let path = self.directory.join(guid);
                            let contents = std::fs::read(&path)
                                .map_err(|error| format!("the downloaded `{name}` couldn't be read: {error}"))?;
                            let _ = std::fs::remove_file(&path);

                            return Ok(Saved {
                                name: name.clone(),
                                contents,
                            });
                        }
                        Some("canceled") => return Err(format!("the download of `{name}` was canceled")),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

/// The sessions whose browser this test process started, which later tests on the slot reuse.
static STARTED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// One test's browser: a browser context of its own, in its slot's `agent-browser` daemon and
/// Chrome, which the tests on the slot share.
#[derive(Debug)]
pub(super) struct Driver {
    session: String,
    /// The Chrome headless shell to run, or `None` for a headed browser, which is `agent-browser`'s own Chrome.
    headless_shell: Option<&'static str>,
    debug: bool,
    /// The page errors of earlier tests, which `agent-browser` can't clear.
    earlier_errors: AtomicUsize,
    /// The CSS that selects the iframe that `within_frame` went into, in the top page.
    frame: Mutex<Option<String>>,
}

impl Driver {
    /// The driver for the browser of `slot`, which one test at a time uses, on the Chrome headless
    /// shell that [`check_requirements`] found.
    pub(super) fn new(slot: usize, headless_shell: Option<&'static str>) -> Self {
        Self {
            session: format!("laravel-{}-{slot}", std::process::id()),
            headless_shell,
            debug: flag("BROWSER_DEBUG"),
            earlier_errors: AtomicUsize::new(0),
            frame: Mutex::new(None),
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

    pub(super) async fn reload(&self) -> Result<(), Failure> {
        self.run(&["reload"]).await.map(drop)
    }

    /// The JavaScript dialog that blocks the page, if one is open.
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

    /// Close the open dialog with its OK button, typing `text` into a prompt first, or with its
    /// Cancel button.
    pub(super) async fn answer_dialog(&self, accept: bool, text: Option<&str>) -> Result<(), Failure> {
        let mut args = vec!["dialog", if accept { "accept" } else { "dismiss" }];
        args.extend(text);

        self.run(&args).await.map(drop)
    }

    /// The iframe that `within_frame` went into, as the CSS that selects it in the top page.
    pub(super) fn frame(&self) -> Option<String> {
        self.frame.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Run the commands that follow inside the iframe that `frame` selects in the top page.
    pub(super) async fn enter_frame(&self, frame: &str) -> Result<(), Failure> {
        self.run(&["frame", frame]).await?;
        *self.frame.lock().unwrap_or_else(PoisonError::into_inner) = Some(frame.to_owned());

        Ok(())
    }

    /// Run the commands that follow in the top page again.
    pub(super) async fn leave_frame(&self) -> Result<(), Failure> {
        *self.frame.lock().unwrap_or_else(PoisonError::into_inner) = None;

        self.run(&["frame", "main"]).await.map(drop)
    }

    /// The ids of the test's tabs, in the order they opened.
    pub(super) async fn tabs(&self) -> Result<Vec<String>, Failure> {
        let list = self.run(&["tab", "list"]).await?;

        Ok(list["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|tab| tab["tabId"].as_str().unwrap_or_default().to_owned())
            .collect())
    }

    /// Go on in the tab `id`.
    pub(super) async fn switch_tab(&self, id: &str) -> Result<(), Failure> {
        // No command runs in the tab the test leaves, so it may close itself at once. A page with a dialog open
        // answers no script, and its tab stays...
        let _ = self.eval(&active(false)).await;
        self.run(&["tab", id]).await?;

        self.eval(&active(true)).await.map(drop)
    }

    /// Save the downloads that the test's tab starts from now on, and report them.
    pub(super) async fn watch_downloads(&self) -> Result<Downloads, Failure> {
        let url = self.run(&["get", "cdp-url"]).await?["cdpUrl"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let tabs = self.run(&["tab", "list"]).await?;
        let tab = tabs["tabs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|tab| tab["active"] == Value::Bool(true))
            .map(|tab| tab["targetId"].clone())
            .ok_or("the browser has no tab open")?;

        let (socket, _) = tokio_tungstenite::connect_async(url.as_str())
            .await
            .map_err(|error| format!("the browser's DevTools connection failed: {error}"))?;
        let directory = super::directory().join("downloads").join(&self.session);
        std::fs::create_dir_all(&directory)
            .map_err(|error| format!("the downloads directory couldn't be created: {error}"))?;
        let mut downloads = Downloads {
            socket,
            calls: 0,
            context: String::new(),
            directory,
        };

        let targets = downloads.call("Target.getTargets", json!({})).await?;
        downloads.context = targets["targetInfos"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|target| target["targetId"] == tab)
            .and_then(|target| target["browserContextId"].as_str())
            .unwrap_or_default()
            .to_owned();
        let behavior = json!({
            "behavior": "allowAndName",
            "browserContextId": downloads.context,
            "downloadPath": downloads.directory,
            "eventsEnabled": true,
        });
        downloads.call("Browser.setDownloadBehavior", behavior).await?;

        Ok(downloads)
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
        // `click` aims at the center of the element's box, which misses a link that wraps across
        // lines, so the mouse clicks where `page.js` finds the element instead...
        let aim = self.page("aim", &json!([element])).await?;
        match aim.as_array() {
            Some(point) => self.click_at(&point[0], &point[1], "left").await,
            None => self.run(&["click", element]).await.map(drop),
        }
    }

    pub(super) async fn right_click(&self, element: &str) -> Result<(), Failure> {
        // `click` only presses the left button...
        let center = self.page("center", &json!([element])).await?;

        self.click_at(&center[0], &center[1], "right").await
    }

    /// Press and release the mouse `button` at a point in the viewport.
    async fn click_at(&self, x: &Value, y: &Value, button: &str) -> Result<(), Failure> {
        let (x, y) = (x.to_string(), y.to_string());

        self.run(&["mouse", "move", &x, &y]).await?;
        self.run(&["mouse", "down", button]).await?;
        self.run(&["mouse", "up", button]).await.map(drop)
    }

    pub(super) async fn fill(&self, element: &str, value: &str) -> Result<(), Failure> {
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
        self.set_checked(element, true).await
    }

    pub(super) async fn uncheck(&self, element: &str) -> Result<(), Failure> {
        self.set_checked(element, false).await
    }

    async fn set_checked(&self, element: &str, checked: bool) -> Result<(), Failure> {
        if self.frame().is_none() {
            return self
                .run(&[if checked { "check" } else { "uncheck" }, element])
                .await
                .map(drop);
        }

        // `agent-browser check` misses where a frame's content starts, so the mouse clicks the box...
        let operation = if checked { "notChecked" } else { "checked" };
        if self.page(operation, &json!([element])).await.is_ok() {
            self.click(element).await?;
        }

        Ok(())
    }

    pub(super) async fn upload(&self, element: &str, paths: &[String]) -> Result<(), Failure> {
        let mut args = vec!["upload", element];
        args.extend(paths.iter().map(String::as_str));

        self.run(&args).await.map(drop)
    }

    pub(super) async fn hover(&self, element: &str) -> Result<(), Failure> {
        if self.frame().is_none() {
            return self.run(&["hover", element]).await.map(drop);
        }

        // `agent-browser hover` misses where a frame's content starts...
        let center = self.page("center", &json!([element])).await?;
        let (x, y) = (center[0].to_string(), center[1].to_string());

        self.run(&["mouse", "move", &x, &y]).await.map(drop)
    }

    pub(super) async fn drag(&self, from: &str, to: &str) -> Result<(), Failure> {
        if self.frame().is_some() {
            return Err(
                "`drag` can't reach inside a frame: `agent-browser drag` misses where the frame's content starts"
                    .to_owned(),
            );
        }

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
        let mut reply = self.eval(&script).await?;
        // The page asked to close its window, so the operation runs in the tab the test goes back to...
        while reply["closing"] == Value::Bool(true) {
            self.run(&["tab", "close"]).await?;
            reply = self.eval(&script).await?;
        }

        match reply.get("ok") {
            Some(value) => Ok(value.clone()),
            None => Err(reply["fail"].as_str().unwrap_or("the page gave no reason").to_owned()),
        }
    }

    /// Whether the browser saved the response of the navigation to `url`, which started at `since` in milliseconds
    /// since the epoch, as a file: a response that's an attachment.
    pub(super) async fn is_download(&self, url: &str, since: f64) -> Result<bool, Failure> {
        let requests = self
            .run(&["network", "requests", "--type", "document", "--filter", url])
            .await?;

        Ok(requests["requests"].as_array().into_iter().flatten().any(|request| {
            request["url"] == url
                && request["timestamp"]
                    .as_f64()
                    .is_some_and(|timestamp| timestamp >= since)
                && request["responseHeaders"].as_object().is_some_and(|headers| {
                    headers.iter().any(|(name, value)| {
                        name.eq_ignore_ascii_case("content-disposition")
                            && value
                                .as_str()
                                .is_some_and(|value| value.trim_start().to_ascii_lowercase().starts_with("attachment"))
                    })
                })
        }))
    }

    /// Evaluate JavaScript in the page, or in the frame that `within_frame` went into, awaiting a promise.
    pub(super) async fn eval(&self, script: &str) -> Result<Value, Failure> {
        // `agent-browser` evaluates in the top page even in a frame. In `with`, the script's globals are the frame's,
        // as `document` and `HTMLInputElement`, which `eval` in the frame would give too, but not where its
        // Content-Security-Policy forbids `eval`...
        let script = match self.frame() {
            Some(frame) => format!(
                "(() => {{ const frame = document.querySelector({})?.contentWindow; if (!frame) throw new Error('the frame left the page'); with (frame) {{ return ({script}); }} }})()",
                Value::from(frame)
            ),
            None => script.to_owned(),
        };
        let encoded = base64::engine::general_purpose::STANDARD.encode(script);
        let data = self.run(&["eval", "-b", &encoded]).await?;

        Ok(data["result"].clone())
    }

    /// Close the browser. It's blocking, since the test's runtime may already be gone.
    pub(super) fn close(&self) {
        started().retain(|session| *session != self.session);

        let _ = self
            .command()
            .arg("close")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();

        // The daemon still answers for a moment after `close`, and a command it answers fails once it
        // exits, so wait for it to go, as `agent-browser` does before it restarts one itself...
        let started = std::time::Instant::now();
        while started.elapsed() < CLOSE_TIMEOUT && self.is_running() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// Whether the session's daemon is still running.
    fn is_running(&self) -> bool {
        let Ok(output) = self.command().args(["session", "list", "--json"]).output() else {
            return false;
        };
        let reply: Value = serde_json::from_slice(&output.stdout).unwrap_or_default();

        reply["data"]["sessions"]
            .as_array()
            .is_some_and(|sessions| sessions.iter().any(|session| *session == self.session.as_str()))
    }

    /// Run one command, such as `["click", "#save"]`, and return its result.
    async fn run(&self, args: &[&str]) -> Result<Value, Failure> {
        self.run_within(args, COMMAND_TIMEOUT).await
    }

    async fn run_within(&self, args: &[&str], limit: Duration) -> Result<Value, Failure> {
        // A batch reads the command from its input, where `agent-browser` can't take a value for one of its options...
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
                // A command that stops before it reads the batch says why in its output...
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
        // A batch replies with a result for its command, or with one error when the browser couldn't start...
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

    /// `agent-browser` for the test's session, with the daemon's options and without the user's own settings.
    fn command(&self) -> std::process::Command {
        let mut command = std::process::Command::new(BINARY);
        // Other options would make `agent-browser` restart the daemon, even before closing it...
        command
            .args(["--session", &self.session])
            .envs(self.options())
            .stdin(Stdio::null());
        for setting in IGNORED_SETTINGS {
            command.env_remove(setting);
        }

        command
    }

    /// The daemon's options, which every command must repeat.
    fn options(&self) -> Vec<(&'static str, &'static str)> {
        let mut options = vec![
            // The daemons a test process leaves behind stop by themselves...
            ("AGENT_BROWSER_IDLE_TIMEOUT_MS", if self.debug { "0" } else { "120000" }),
            (
                "AGENT_BROWSER_HEADED",
                if self.headless_shell.is_none() { "true" } else { "false" },
            ),
            ("AGENT_BROWSER_CONFIG", configuration()),
        ];
        if let Some(shell) = self.headless_shell {
            options.push(("AGENT_BROWSER_EXECUTABLE_PATH", shell));
        }

        options
    }
}

/// An empty `agent-browser` configuration. Naming it keeps `agent-browser` from reading the user's
/// and the project's, which could run a test in the user's own browser.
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

/// The command that installs the tested versions of `agent-browser` and Chrome headless shell.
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

/// Check once that `agent-browser` and Chrome headless shell are installed and new enough, and
/// return the headless shell. A headed browser has none, since a headless shell can't show a
/// window: it's `agent-browser`'s own Chrome, which `agent-browser install` installs.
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

/// The Chrome headless shell in `BROWSER_EXECUTABLE_PATH`, or else the newest one the install
/// command installed, in `<platform>-<version>/chrome-headless-shell-<platform>/`.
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

/// The last word of what `program --version` prints, such as `0.38.1` or `159.0.8154.112`.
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
        assert!(is_at_least("0.38", "0.38"));
        assert!(is_at_least("0.38.1", "0.38"));
        assert!(is_at_least("0.100.0", "0.38"));
        assert!(is_at_least("159.0.8154.112", "159"));
        assert!(is_at_least("160.0.1.2", "159"));
    }

    #[test]
    fn a_version_below_the_minimum_is_not_at_least_it() {
        assert!(!is_at_least("0.9.9", "0.38"));
        assert!(!is_at_least("0.37.12", "0.38"));
        assert!(!is_at_least("158.9.9999.999", "159"));
        assert!(!is_at_least("", "159"));
    }

    #[test]
    fn the_tested_versions_are_at_least_the_minimums() {
        assert!(is_at_least(AGENT_BROWSER_VERSION, AGENT_BROWSER_MINIMUM));
        assert!(is_at_least(HEADLESS_SHELL_VERSION, HEADLESS_SHELL_MINIMUM));
    }
}
