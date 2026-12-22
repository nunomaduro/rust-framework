//! The server that a test's browser visits, and a browser context for each visit.

use std::convert::Infallible;
use std::fs::{File, OpenOptions, TryLockError};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use ::url::{Origin, Position, Url};
use axum::body::Body;
use axum::serve::ListenerExt as _;
use http::header;
use serde_json::{Map, Value};
use tokio::sync::{OnceCell, oneshot};
use tower::ServiceExt;

use super::driver::{Driver, Failure};
use crate::Error;
use crate::cookie::PlaintextCookies;
use crate::errors::{Handled, RecordReports};
use crate::foundation::Application;
use crate::session::SessionSeed;

/// Says which visit a request comes from. The application never sees it.
const VISIT_COOKIE: &str = "laravel_browser_visit";

#[derive(Debug, Default)]
pub(super) struct Browser {
    /// Shared by every visit, so a test takes one slot and never waits on itself.
    host: OnceCell<Arc<Host>>,
    /// Each page holds its own, so a context without another owner is unused.
    contexts: Mutex<Vec<Arc<BrowserContext>>>,
    visits: AtomicUsize,
    sessions: AtomicUsize,
}

impl Browser {
    pub(super) async fn new_context(application: &Application) -> Arc<BrowserContext> {
        let browser = Self::of(application);
        let host = browser
            .host
            .get_or_init(|| async { Arc::new(Host::start(application).await) })
            .await;
        // A page that the test dropped leaves its session to the next visit...
        let session = match browser.take_unused() {
            Some(context) => context.session,
            None => browser.sessions.fetch_add(1, Ordering::Relaxed) + 1,
        };
        let visit = browser.visits.fetch_add(1, Ordering::Relaxed) + 1;

        let context = Arc::new(BrowserContext::start(Arc::clone(host), session, visit).await);
        browser.contexts().push(Arc::clone(&context));
        context
    }

    fn of(application: &Application) -> Arc<Self> {
        // Visits that start together share one browser...
        static ADDING: Mutex<()> = Mutex::new(());

        let _adding = ADDING.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(browser) = application.services().built::<Self>() {
            return browser;
        }

        let browser = Arc::new(Self::default());
        application.services().insert(Arc::clone(&browser));
        browser
    }

    fn take_unused(&self) -> Option<Arc<BrowserContext>> {
        let mut contexts = self.contexts();
        let unused = contexts.iter().position(|context| Arc::strong_count(context) == 1)?;

        Some(contexts.swap_remove(unused))
    }

    fn contexts(&self) -> MutexGuard<'_, Vec<Arc<BrowserContext>>> {
        self.contexts.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
pub(super) struct Host {
    pub(super) origin: Url,
    app_origin: Option<Origin>,
    visits: Arc<Visits>,
    stop: Option<oneshot::Sender<()>>,
    slot: Slot,
}

impl Host {
    async fn start(application: &Application) -> Self {
        let slot = Slot::lease().await;

        let listener = tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .await
            .unwrap_or_else(|error| panic!("the browser test server couldn't bind a port: {error}"));
        let address = listener.local_addr().expect("a bound listener has an address");
        let origin = Url::parse(&format!("http://{address}")).expect("a socket address makes a valid URL");

        let visits = Arc::new(Visits::default());
        let router = router(application, Arc::clone(&visits));
        let (stop, stopped) = oneshot::channel::<()>();
        // Send each response chunk as soon as it's written, as the application's own server does...
        let listener = listener.tap_io(|stream| {
            let _ = stream.set_nodelay(true);
        });
        let service = router.into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(
            axum::serve(listener, service)
                .with_graceful_shutdown(async {
                    let _ = stopped.await;
                })
                .into_future(),
        );

        Self {
            origin,
            app_origin: Url::parse(&application.config().app.url).ok().map(|url| url.origin()),
            visits,
            stop: Some(stop),
            slot,
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }
}

#[derive(Debug)]
pub(super) struct BrowserContext {
    pub(super) driver: Driver,
    pub(super) host: Arc<Host>,
    session: usize,
    visit: usize,
    served: Arc<Served>,
}

impl BrowserContext {
    async fn start(host: Arc<Host>, session: usize, visit: usize) -> Self {
        let driver = Driver::new(host.slot.number, session, host.slot.headless_shell);
        let opened = async {
            driver.launch().await?;
            driver
                .set_hidden_cookie(VISIT_COOKIE, &visit.to_string(), host.origin.as_str())
                .await
        };
        if let Err(failure) = opened.await {
            driver.close();
            panic!("the browser couldn't start: {failure}");
        }

        let served = Arc::new(Served::default());
        host.visits.all().push((visit, Arc::clone(&served)));

        Self {
            driver,
            host,
            session,
            visit,
            served,
        }
    }

    /// A path, and a URL on `APP_URL`'s origin, go to the test's server.
    pub(super) fn resolve(&self, url: &str) -> String {
        let path = match Url::parse(url) {
            Ok(absolute) if self.host.app_origin == Some(absolute.origin()) => {
                absolute[Position::BeforePath..].to_owned()
            }
            Ok(_) => return url.to_owned(),
            Err(_) => url.to_owned(),
        };

        self.host.origin.join(&path).map_or(path, String::from)
    }

    pub(super) fn login(&self, session: Map<String, Value>) {
        *self.served.login() = Some(session);
    }

    /// Set a cookie that the application reads as `value`, even when its middleware decrypts cookies.
    pub(super) async fn cookie(&self, name: &str, value: &str) -> Result<(), Failure> {
        // The `cookie` crate encodes a whole cookie, so the value is what follows its name...
        let encoded = cookie::Cookie::new(name, value).encoded().to_string();
        let encoded = encoded.split_once('=').map_or("", |(_, value)| value);

        self.driver.set_cookie(name, encoded, self.host.origin.as_str()).await?;
        self.served.cookies().push((name.to_owned(), value.to_owned()));

        Ok(())
    }

    pub(super) fn reports(&self) -> Vec<Arc<Error>> {
        self.served.reports().clone()
    }
}

impl Drop for BrowserContext {
    fn drop(&mut self) {
        self.host.visits.all().retain(|(visit, _)| *visit != self.visit);
        self.driver.release();
    }
}

#[derive(Debug, Default)]
struct Visits(Mutex<Vec<(usize, Arc<Served>)>>);

impl Visits {
    fn all(&self) -> MutexGuard<'_, Vec<(usize, Arc<Served>)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn of(&self, visit: Option<&str>) -> Arc<Served> {
        let visits = self.all();
        let found = match visits.as_slice() {
            // A sandboxed frame's requests carry no cookies, but only one visit can send them here...
            [(_, only)] => Some(only),
            several => several
                .iter()
                .find(|(number, _)| visit.is_some_and(|visit| visit == number.to_string()))
                .map(|(_, served)| served),
        };

        found.cloned().unwrap_or_default()
    }
}

fn take_visit(headers: &mut http::HeaderMap) -> Option<String> {
    let cookies = headers.get(header::COOKIE)?.to_str().ok()?;
    let (visits, others): (Vec<&str>, Vec<&str>) = cookies
        .split("; ")
        .partition(|cookie| cookie.split_once('=').is_some_and(|(name, _)| name == VISIT_COOKIE));
    let visit = visits.first()?.split_once('=')?.1.to_owned();
    let others = others.join("; ");

    if others.is_empty() {
        headers.remove(header::COOKIE);
    } else {
        let others = others.parse().expect("part of a header is a valid header");
        headers.insert(header::COOKIE, others);
    }

    Some(visit)
}

#[derive(Debug, Default)]
struct Served {
    /// Logs the visit's user in, until a response starts a session.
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

fn router(application: &Application, visits: Arc<Visits>) -> axum::Router {
    let inner = application.router().clone();
    let session_cookie = format!("{}=", application.config().session.cookie);

    axum::Router::new().fallback_service(tower::service_fn(move |mut request: http::Request<Body>| {
        let inner = inner.clone();
        let visit = take_visit(request.headers_mut());
        let served = visits.of(visit.as_deref());
        let session_cookie = session_cookie.clone();

        async move {
            let extensions = request.extensions_mut();
            extensions.insert(served.reports.clone());
            let cookies = served.cookies().clone();
            if !cookies.is_empty() {
                extensions.insert(PlaintextCookies(cookies));
            }

            let login = served.login().clone();
            let logs_in = login.is_some();
            if let Some(login) = login {
                extensions.insert(SessionSeed(login));
            }

            let response = inner.oneshot(request).await.unwrap_or_else(|never| match never {});
            // An error that failed the request is on the response instead of among the reports...
            if let Some(handled) = response
                .extensions()
                .get::<Handled>()
                .filter(|handled| handled.reported)
            {
                served.reports().push(Arc::clone(&handled.error));
            }

            // From the first session on, the session keeps the user, so logging out works...
            let started = response
                .headers()
                .get_all(header::SET_COOKIE)
                .iter()
                .any(|value| value.as_bytes().starts_with(session_cookie.as_bytes()));
            if started && logs_in {
                *served.login() = None;
            }

            Ok::<_, Infallible>(response)
        }
    }))
}

#[derive(Debug)]
struct Slot {
    lock: File,
    number: usize,
    headless_shell: Option<&'static str>,
}

impl Slot {
    async fn lease() -> Self {
        let headless_shell = super::driver::check_requirements().await;
        let (lock, number) = lock_slot().await;

        Self {
            lock,
            number,
            headless_shell,
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        // Unlock explicitly, since a spawned process may still hold a copy of the descriptor...
        let _ = self.lock.unlock();
    }
}

async fn lock_slot() -> (File, usize) {
    let max = std::env::var("BROWSER_MAX_SESSIONS")
        .ok()
        .and_then(|max| max.trim().parse::<usize>().ok())
        .filter(|&max| max > 0)
        .unwrap_or_else(|| {
            // More browsers than cores add little, and more than 8 could fill a large machine's memory...
            std::thread::available_parallelism().map_or(1, |cores| cores.get().min(8))
        });
    let directory = super::directory();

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
