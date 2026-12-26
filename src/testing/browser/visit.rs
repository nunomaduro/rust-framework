use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;
use tokio::sync::Notify;
use tokio::time::Instant;

#[derive(Clone, Debug)]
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

#[derive(Clone, Debug)]
pub(super) struct Request {
    session: String,
    pub(super) url: String,
}

#[derive(Clone, Debug, Default)]
pub(super) struct Tab {
    /// The ID of the tab's target, which is also the ID of its main frame.
    pub(super) id: String,
    pub(super) session: String,
    opener: Option<String>,
    pub(super) document: String,
    loaded: String,
    pub(super) dialog: Option<Dialog>,
    pub(super) has_crashed: bool,
    /// The ID of the request for the tab's next document.
    navigation: String,
    /// When Chrome dropped that request without opening a page, in milliseconds since the Unix epoch.
    pub(super) dropped_at: Option<f64>,
    /// The sessions of the workers that the tab's page started.
    workers: Vec<String>,
    /// The requests of the tab and its workers that haven't finished, by their IDs.
    pub(super) requests: HashMap<String, Request>,
    pub(super) requested_at: Option<Instant>,
}

impl Tab {
    pub(super) fn is_loaded(&self) -> bool {
        !self.document.is_empty() && self.loaded == self.document
    }
}

#[derive(Debug, Default)]
pub(super) struct Visit {
    state: Mutex<State>,
    changed: Notify,
}

#[derive(Debug, Default)]
struct State {
    tabs: Vec<Tab>,
    current: String,
    size: Option<Value>,
    is_offline: bool,
    /// The commands that set up each tab and worker, such as with a time zone.
    emulation: Vec<(&'static str, Value)>,
    console: Vec<String>,
    errors: Vec<String>,
}

impl Visit {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn tabs(&self) -> Vec<String> {
        self.state().tabs.iter().map(|tab| tab.id.clone()).collect()
    }

    pub(super) fn current(&self) -> Option<Tab> {
        let state = self.state();

        state.tabs.iter().find(|tab| tab.id == state.current).cloned()
    }

    pub(super) fn switch_to(&self, id: &str) {
        id.clone_into(&mut self.state().current);
    }

    pub(super) fn size(&self) -> Option<Value> {
        self.state().size.clone()
    }

    pub(super) fn set_size(&self, size: Value) {
        self.state().size = Some(size);
    }

    pub(super) fn is_offline(&self) -> bool {
        self.state().is_offline
    }

    pub(super) fn set_offline(&self, is_offline: bool) {
        self.state().is_offline = is_offline;
    }

    pub(super) fn emulation(&self) -> Vec<(&'static str, Value)> {
        self.state().emulation.clone()
    }

    pub(super) fn add_emulation(&self, method: &'static str, params: Value) {
        self.state().emulation.push((method, params));
    }

    pub(super) fn console(&self) -> Vec<String> {
        self.state().console.clone()
    }

    pub(super) fn errors(&self) -> Vec<String> {
        self.state().errors.clone()
    }

    pub(super) async fn wait_for<T>(&self, session: &str, find: impl Fn(Option<&Tab>) -> Option<T>) -> T {
        loop {
            let mut changed = std::pin::pin!(self.changed.notified());
            changed.as_mut().enable();
            if let Some(found) = find(self.state().tabs.iter().find(|tab| tab.session == session)) {
                return found;
            }

            changed.await;
        }
    }

    pub(super) fn tab_opened(&self, session: &str, target: &Value) {
        let id = text(&target["targetId"]);

        let mut state = self.state();
        state.current.clone_from(&id);
        state.tabs.push(Tab {
            id,
            session: session.to_owned(),
            opener: target["openerId"].as_str().map(str::to_owned),
            ..Tab::default()
        });
        drop(state);

        self.changed.notify_waiters();
    }

    pub(super) fn worker_started(&self, tab: &str, session: &str) {
        if let Some(tab) = self.state().tabs.iter_mut().find(|open| open.session == tab) {
            tab.workers.push(session.to_owned());
        }
    }

    /// Return whether a session is of a worker that a tab's page started.
    pub(super) fn has_worker(&self, session: &str) -> bool {
        self.state()
            .tabs
            .iter()
            .any(|tab| tab.workers.iter().any(|worker| worker == session))
    }

    /// Forget a tab or worker, and return the sessions of the workers that closed with it.
    pub(super) fn closed(&self, session: &str) -> Vec<String> {
        let mut workers = Vec::new();

        let mut state = self.state();
        for tab in &mut state.tabs {
            tab.workers.retain(|worker| worker != session);
            // A worker that ends doesn't report how its requests ended...
            tab.requests.retain(|_, request| request.session != session);
        }
        if let Some(index) = state.tabs.iter().position(|tab| tab.session == session) {
            let closed = state.tabs.remove(index);
            workers = closed.workers;
            if state.current == closed.id {
                let opener = state.tabs.iter().find(|tab| Some(&tab.id) == closed.opener.as_ref());
                let next = opener.or(state.tabs.last()).map(|tab| tab.id.clone());
                state.current = next.unwrap_or_default();
            }
        }
        drop(state);

        self.changed.notify_waiters();

        workers
    }

    /// Record what a tab or one of its workers did, and return whether it opened a dialog that the driver closes by itself.
    pub(super) fn receive(&self, session: &str, event: &str, params: &Value) -> bool {
        let mut closes_dialog = false;

        let mut state = self.state();
        let State {
            tabs, console, errors, ..
        } = &mut *state;
        let Some(tab) = tabs
            .iter_mut()
            .find(|tab| tab.session == session || tab.workers.iter().any(|worker| worker == session))
        else {
            return false;
        };
        let is_worker = tab.session != session;

        match event {
            // Unlike `Page.frameNavigated`, Chrome repeats these events to a tab that just opened...
            "Page.lifecycleEvent" if params["frameId"] == tab.id.as_str() => match params["name"].as_str() {
                Some("init" | "commit") => {
                    let document = text(&params["loaderId"]);
                    if tab.document != document {
                        // The page that left doesn't report how its requests ended...
                        tab.requests.retain(|id, _| *id == document);
                        tab.document = document;
                    }
                }
                Some("load") => tab.loaded = text(&params["loaderId"]),
                _ => return false,
            },
            "Page.javascriptDialogOpening" => {
                let kind = text(&params["type"]);
                closes_dialog = !matches!(kind.as_str(), "confirm" | "prompt");
                if !closes_dialog {
                    tab.dialog = Some(Dialog {
                        kind,
                        message: text(&params["message"]),
                        default: text(&params["defaultPrompt"]),
                    });
                }
            }
            "Page.javascriptDialogClosed" => tab.dialog = None,
            "Inspector.targetCrashed" => tab.has_crashed = true,
            "Runtime.consoleAPICalled" => {
                let values: Vec<String> = params["args"].as_array().into_iter().flatten().map(shown).collect();
                console.push(format!("[{}] {}", text(&params["type"]), values.join(" ")));
            }
            // The browser writes its own errors, such as a script that failed to load. A worker reports its errors itself...
            "Log.entryAdded" if params["entry"]["level"] == "error" && params["entry"]["source"] != "worker" => {
                let entry = &params["entry"];
                console.push(format!("[error] {} ({})", text(&entry["text"]), text(&entry["url"])));
            }
            // An event stream stays open, and Chrome never tells the tab that a worker's script, which has no loader, ended...
            "Network.requestWillBeSent"
                if params["type"] != "EventSource" && (is_worker || params["loaderId"] != "") =>
            {
                let id = text(&params["requestId"]);
                if params["type"] == "Document" && params["frameId"] == tab.id.as_str() {
                    tab.navigation.clone_from(&id);
                    tab.dropped_at = None;
                }
                let request = Request {
                    session: session.to_owned(),
                    url: text(&params["request"]["url"]),
                };
                tab.requests.insert(id, request);
                tab.requested_at = Some(Instant::now());
            }
            "Network.loadingFinished" | "Network.loadingFailed" => {
                let id = params["requestId"].as_str().unwrap_or_default();
                // Chrome cancels the request of a navigation that opens no page, such as a download or a `204`...
                if params["canceled"] == true && tab.navigation == id {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
                    tab.dropped_at = Some(now.as_secs_f64() * 1000.0);
                }
                if tab.requests.remove(id).is_some() {
                    tab.requested_at = Some(Instant::now());
                }
            }
            "Runtime.exceptionThrown" => errors.push(thrown(&params["exceptionDetails"])),
            _ => return false,
        }
        drop(state);

        self.changed.notify_waiters();

        closes_dialog
    }
}

pub(super) fn thrown(details: &Value) -> String {
    match &details["exception"] {
        Value::Null => text(&details["text"]),
        exception => shown(exception),
    }
}

fn shown(value: &Value) -> String {
    let preview = &value["preview"];
    let is_array = value["subtype"] == "array";

    // An error, a date, or an element reads better by its description than by its properties...
    if (is_array || value["subtype"].is_null())
        && let Some(properties) = preview["properties"].as_array()
    {
        let mut items: Vec<String> = properties
            .iter()
            .map(|property| {
                let mut shown = text(&property["value"]);
                if property["type"] == "string" {
                    shown = format!("\"{shown}\"");
                }

                if is_array {
                    shown
                } else {
                    format!("{}: {shown}", text(&property["name"]))
                }
            })
            .collect();
        if preview["overflow"] == true {
            items.push("...".to_owned());
        }
        let items = items.join(", ");

        return if is_array {
            format!("[{items}]")
        } else {
            format!("{{{items}}}")
        };
    }

    match (&value["value"], value["description"].as_str()) {
        (Value::String(text), _) => text.clone(),
        (Value::Null, Some(description)) => description.to_owned(),
        (Value::Null, None) if value["type"] == "undefined" => "undefined".to_owned(),
        (value, _) => value.to_string(),
    }
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}
