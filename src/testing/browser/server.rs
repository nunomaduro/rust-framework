//! The test's browser and the server it visits: the test's application, served on a local port.

use std::fs::{File, OpenOptions, TryLockError};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use ::url::Url;
use axum::body::Body;
use http::header;
use serde_json::{Map, Value};
use tokio::sync::oneshot;
use tower::ServiceExt;

use super::driver::Session;
use crate::cookie::PlaintextCookies;
use crate::errors::{Handled, RecordReports};
use crate::foundation::Application;
use crate::session::SessionSeed;

/// The browser a test visits pages with, and the server that serves the test's application to it.
/// The application keeps it as a service, so each test has one, and its pages share cookies.
#[derive(Debug)]
pub(super) struct Browser {
    pub(super) session: Session,
    /// The server's origin, such as `http://127.0.0.1:53124`.
    pub(super) origin: Url,
    pub(super) served: Arc<Served>,
    stop: Option<oneshot::Sender<()>>,
    slot: Option<File>,
}

/// What the test adds to each request the browser sends.
#[derive(Debug, Default)]
pub(super) struct Served {
    /// The session values that log the test's user in, until a response starts a session.
    pub(super) login: Mutex<Option<Map<String, Value>>>,
    /// Cookies the test gave in plain text, which the application reads unencrypted.
    pub(super) cookies: Mutex<Vec<(String, String)>>,
    /// Errors the application reported while serving the browser.
    pub(super) reports: RecordReports,
}

impl Browser {
    /// The application's browser, started on the first visit.
    pub(super) async fn of(application: &Application) -> Arc<Self> {
        if let Some(browser) = application.services().built::<Self>() {
            return browser;
        }

        let browser = Arc::new(Self::start(application).await);
        application.services().insert(Arc::clone(&browser));
        browser
    }

    async fn start(application: &Application) -> Self {
        let debug = flag("BROWSER_DEBUG");
        // Check for the driver before waiting for a slot, so a missing driver fails at once...
        super::driver::check_version().await;
        let slot = lease().await;

        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap_or_else(|error| panic!("the browser test server couldn't bind a port: {error}"));
        let address = listener.local_addr().expect("a bound listener has an address");
        let origin = Url::parse(&format!("http://{address}")).expect("a socket address makes a valid URL");

        let served = Arc::new(Served::default());
        let router = router(application, Arc::clone(&served));
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(crate::foundation::serve_for_testing(listener, router, async {
            let _ = stopped.await;
        }));

        let session = Session::new(debug || flag("BROWSER_HEADED"), debug);
        if let Err(failure) = session.launch().await {
            session.close();
            panic!("the browser couldn't start: {failure}");
        }

        Self {
            session,
            origin,
            served,
            stop: Some(stop),
            slot: Some(slot),
        }
    }

    /// The URL to open for `url`. A path, and a URL on `APP_URL`'s origin, go to the test's
    /// server. Other URLs stay as they are.
    pub(super) fn resolve(&self, application: &Application, url: &str) -> String {
        if let Ok(absolute) = Url::parse(url) {
            let app_url = Url::parse(&application.config().app.url).ok();
            if app_url.is_none_or(|app_url| app_url.origin() != absolute.origin()) {
                return url.to_owned();
            }
            let mut moved = self.origin.clone();
            moved.set_path(absolute.path());
            moved.set_query(absolute.query());
            moved.set_fragment(absolute.fragment());
            return moved.into();
        }

        let path = format!("/{}", url.trim_start_matches('/'));
        self.origin.join(&path).map_or_else(
            |_| format!("{}{}", self.origin.as_str().trim_end_matches('/'), path),
            String::from,
        )
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.session.close();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        // Explicit `LOCK_UN` releases the lock even while another thread's spawned process holds...
        // a copy of the descriptor, as in the database slots...
        if let Some(slot) = self.slot.take() {
            let _ = slot.unlock();
        }
    }
}

/// The application's router, behind a service that adds the test's extensions to each request.
fn router(application: &Application, served: Arc<Served>) -> axum::Router {
    let inner = application.router().clone();
    let session_cookie = format!("{}=", application.config().session.cookie);

    axum::Router::new().fallback_service(tower::service_fn(move |mut request: http::Request<Body>| {
        let inner = inner.clone();
        let served = Arc::clone(&served);
        let session_cookie = session_cookie.clone();

        async move {
            let extensions = request.extensions_mut();
            extensions.insert(served.reports.clone());
            let cookies = lock(&served.cookies).clone();
            if !cookies.is_empty() {
                extensions.insert(PlaintextCookies(cookies));
            }
            let login = lock(&served.login).clone();
            if let Some(login) = login.clone() {
                extensions.insert(SessionSeed(login));
            }

            let response = inner.oneshot(request).await;
            // An error that failed the request is on the response, not among the reports...
            if let Ok(response) = &response
                && let Some(handled) = response
                    .extensions()
                    .get::<Handled>()
                    .filter(|handled| handled.reported)
            {
                lock(&served.reports.0).push(Arc::clone(&handled.error));
            }
            // Once a response starts a session, the session keeps the user, and logging out ends it...
            let started = response.as_ref().is_ok_and(|response| {
                response
                    .headers()
                    .get_all(header::SET_COOKIE)
                    .iter()
                    .any(|value| value.as_bytes().starts_with(session_cookie.as_bytes()))
            });
            if started && login.is_some() {
                *lock(&served.login) = None;
            }

            response
        }
    }))
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether an environment variable such as `BROWSER_HEADED` is `true` or `1`.
pub(super) fn flag(name: &str) -> bool {
    std::env::var(name).is_ok_and(|value| matches!(value.trim().to_ascii_lowercase().as_str(), "true" | "1"))
}

/// Wait for one of the browser slots, so tests in every thread and process together run at most
/// `BROWSER_MAX_SESSIONS` browsers at once. Each browser takes about 400 MB.
async fn lease() -> File {
    let max = std::env::var("BROWSER_MAX_SESSIONS")
        .ok()
        .and_then(|max| max.trim().parse::<usize>().ok())
        .filter(|&max| max > 0)
        .unwrap_or_else(|| {
            std::thread::available_parallelism()
                .map_or(1, |cores| cores.get() / 2)
                .clamp(1, 4)
        });
    let directory = std::env::temp_dir().join("laravel-rust-browsers");
    std::fs::create_dir_all(&directory)
        .unwrap_or_else(|error| panic!("the browser slots' directory couldn't be created: {error}"));

    loop {
        for number in 1..=max {
            let path = directory.join(format!("{number}.lock"));
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(&path)
                .unwrap_or_else(|error| panic!("the browser slot `{}` couldn't be opened: {error}", path.display()));
            match file.try_lock() {
                Ok(()) => return file,
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => {
                    panic!("the browser slot `{}` couldn't be locked: {error}", path.display())
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
