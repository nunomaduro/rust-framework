//! The test's browser and the server it visits: the test's application, served on a local port.

use std::fs::{File, OpenOptions, TryLockError};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ::url::{Origin, Position, Url};
use axum::body::Body;
use http::header;
use serde_json::{Map, Value};
use tokio::sync::oneshot;
use tower::ServiceExt;

use super::driver::{Driver, Failure};
use crate::Error;
use crate::cookie::PlaintextCookies;
use crate::errors::{Handled, RecordReports};
use crate::foundation::Application;
use crate::session::SessionSeed;

/// A test's browser, and the server that serves the test's application to it.
#[derive(Debug)]
pub(super) struct Browser {
    pub(super) driver: Driver,
    pub(super) origin: Url,
    /// `APP_URL`'s origin, whose URLs go to the test's server.
    app_origin: Option<Origin>,
    served: Arc<Served>,
    stop: Option<oneshot::Sender<()>>,
    slot: File,
}

impl Browser {
    pub(super) async fn of(application: &Application) -> Arc<Self> {
        if let Some(browser) = application.services().built::<Self>() {
            return browser;
        }

        let browser = Arc::new(Self::start(application).await);
        application.services().insert(Arc::clone(&browser));
        browser
    }

    async fn start(application: &Application) -> Self {
        // A missing driver should fail at once, not after waiting for a slot...
        super::driver::check_requirements().await;
        let (slot, number) = lease().await;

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

        let driver = Driver::new(number);
        if let Err(failure) = driver.launch().await {
            driver.close();
            panic!("the browser couldn't start: {failure}");
        }

        Self {
            driver,
            origin,
            app_origin: Url::parse(&application.config().app.url).ok().map(|url| url.origin()),
            served,
            stop: Some(stop),
            slot,
        }
    }

    /// The URL to open for `url`. A path, and a URL on `APP_URL`'s origin, go to the test's server.
    pub(super) fn resolve(&self, url: &str) -> String {
        let path = match Url::parse(url) {
            Ok(absolute) if self.app_origin == Some(absolute.origin()) => absolute[Position::BeforePath..].to_owned(),
            Ok(_) => return url.to_owned(),
            Err(_) => url.to_owned(),
        };

        self.origin.join(&path).map_or(path, String::from)
    }

    /// Log the test's user in on the first session the browser starts.
    pub(super) fn login(&self, session: Map<String, Value>) {
        *self.served.login() = Some(session);
    }

    /// Set a cookie in the browser, which the application reads as `value` even when its
    /// middleware decrypts cookies.
    pub(super) async fn cookie(&self, name: &str, value: &str) -> Result<(), Failure> {
        // The `cookie` crate encodes a whole cookie, so the value is what follows its name...
        let encoded = cookie::Cookie::new(name, value).encoded().to_string();
        let encoded = encoded.split_once('=').map_or("", |(_, value)| value);

        self.driver.set_cookie(name, encoded, self.origin.as_str()).await?;
        self.served.cookies().push((name.to_owned(), value.to_owned()));

        Ok(())
    }

    /// The errors the application reported while serving the browser.
    pub(super) fn reports(&self) -> Vec<Arc<Error>> {
        self.served.reports().clone()
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        self.driver.release();
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        // Unlock explicitly, since a spawned process may still hold a copy of the descriptor...
        let _ = self.slot.unlock();
    }
}

/// What the test adds to each request the browser sends.
#[derive(Debug, Default)]
struct Served {
    /// The session that logs the test's user in, until a response starts a session.
    login: Mutex<Option<Map<String, Value>>>,
    cookies: Mutex<Vec<(String, String)>>,
    reports: RecordReports,
}

impl Served {
    fn login(&self) -> MutexGuard<'_, Option<Map<String, Value>>> {
        self.login.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn cookies(&self) -> MutexGuard<'_, Vec<(String, String)>> {
        self.cookies.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn reports(&self) -> MutexGuard<'_, Vec<Arc<Error>>> {
        self.reports.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The application's router, adding the test's login, cookies, and error reports to each request.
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
            let cookies = served.cookies().clone();
            if !cookies.is_empty() {
                extensions.insert(PlaintextCookies(cookies));
            }
            let login = served.login().clone();
            if let Some(login) = login.clone() {
                extensions.insert(SessionSeed(login));
            }

            let response = inner.oneshot(request).await;
            // An error that failed the request is on the response instead of among the reports...
            if let Ok(response) = &response
                && let Some(handled) = response
                    .extensions()
                    .get::<Handled>()
                    .filter(|handled| handled.reported)
            {
                served.reports().push(Arc::clone(&handled.error));
            }
            // From the first session on, the session keeps the user, so logging out works...
            let started = response.as_ref().is_ok_and(|response| {
                response
                    .headers()
                    .get_all(header::SET_COOKIE)
                    .iter()
                    .any(|value| value.as_bytes().starts_with(session_cookie.as_bytes()))
            });
            if started && login.is_some() {
                *served.login() = None;
            }

            response
        }
    }))
}

/// Wait for a browser slot, so every test process together runs at most `BROWSER_MAX_SESSIONS` browsers.
async fn lease() -> (File, usize) {
    let max = std::env::var("BROWSER_MAX_SESSIONS")
        .ok()
        .and_then(|max| max.trim().parse::<usize>().ok())
        .filter(|&max| max > 0)
        .unwrap_or_else(|| {
            // One browser per core, as more add little; at most 8, since each takes about 400 MB...
            std::thread::available_parallelism().map_or(1, |cores| cores.get().min(8))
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
                Ok(()) => return (file, number),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => {
                    panic!("the browser slot `{}` couldn't be locked: {error}", path.display())
                }
            }
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}
