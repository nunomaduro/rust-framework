use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ::url::{Origin, Position, Url};
use axum::body::Body;
use axum::response::Response;
use axum::serve::ListenerExt as _;
use http::header;
use serde_json::{Map, Value};
use tokio::sync::{OnceCell, oneshot};
use tower::ServiceExt;

use super::chrome::Failure;
use super::driver::Driver;
use super::slot::Slot;
use crate::Error;
use crate::cookie::PlaintextCookies;
use crate::errors::{Handled, HideErrorDetails, RecordReports};
use crate::foundation::Application;
use crate::session::SessionSeed;
use crate::view::BrowserTest;

const VISIT_COOKIE: &str = "laravel_browser_visit";

#[derive(Debug, Default)]
pub(super) struct Browser {
    /// The server and slot that every visit shares, so a test never waits on itself for a slot.
    host: OnceCell<Arc<Host>>,
    /// The contexts of the open pages. The next visit closes those whose page the test dropped.
    contexts: Mutex<Vec<Arc<BrowserContext>>>,
    last_visit: AtomicUsize,
}

impl Browser {
    pub(super) async fn new_context(application: &Application) -> Arc<BrowserContext> {
        let browser = Self::of(application);
        let host = browser
            .host
            .get_or_init(|| async { Arc::new(Host::start(application).await) })
            .await;
        drop(browser.take_unused());
        let visit = browser.last_visit.fetch_add(1, Ordering::Relaxed) + 1;

        let context = Arc::new(BrowserContext::start(Arc::clone(host), visit).await);
        browser.contexts().push(Arc::clone(&context));

        context
    }

    fn of(application: &Application) -> Arc<Self> {
        static ADDING: Mutex<()> = Mutex::new(());

        let _adding = ADDING.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(browser) = application.services().built::<Self>() {
            return browser;
        }

        let browser = Arc::new(Self::default());
        application.services().insert(Arc::clone(&browser));
        application.services().insert(Arc::new(BrowserTest));

        browser
    }

    fn take_unused(&self) -> Vec<Arc<BrowserContext>> {
        self.contexts()
            .extract_if(.., |context| Arc::strong_count(context) == 1)
            .collect()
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

        let app_origin = Url::parse(&application.config().app.url).ok().map(|url| url.origin());

        Self {
            origin,
            app_origin,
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
    visit: usize,
    served: Arc<Served>,
}

impl BrowserContext {
    async fn start(host: Arc<Host>, visit: usize) -> Self {
        let driver = Self::launch(&host, visit)
            .await
            .unwrap_or_else(|failure| panic!("the browser couldn't start: {failure}"));

        let served = Arc::new(Served::default());
        host.visits.all().push((visit, Arc::clone(&served)));

        Self {
            driver,
            host,
            visit,
            served,
        }
    }

    async fn launch(host: &Host, visit: usize) -> Result<Driver, Failure> {
        let driver = Driver::launch(host.slot.number, host.slot.executable).await?;
        driver
            .set_cookie(VISIT_COOKIE, &visit.to_string(), host.origin.as_str(), true)
            .await?;

        Ok(driver)
    }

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

    pub(super) async fn cookie(&self, name: &str, value: &str) -> Result<(), Failure> {
        // The `cookie` crate encodes only whole cookies, so take the value from one...
        let encoded = cookie::Cookie::new(name, value).encoded().to_string();
        let encoded = encoded.split_once('=').map_or("", |(_, value)| value);

        self.driver
            .set_cookie(name, encoded, self.host.origin.as_str(), false)
            .await?;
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

    async fn answer(
        self: Arc<Self>,
        router: axum::Router,
        mut request: http::Request<Body>,
        session_cookie: String,
    ) -> Response {
        let extensions = request.extensions_mut();
        extensions.insert(self.reports.clone());
        // The debug page shows source code, so an assertion could find its own text there...
        extensions.insert(HideErrorDetails);
        let cookies = self.cookies().clone();
        if !cookies.is_empty() {
            extensions.insert(PlaintextCookies(cookies));
        }

        let login = self.login().clone();
        let logs_in = login.is_some();
        if let Some(login) = login {
            extensions.insert(SessionSeed(login));
        }

        let response = router.oneshot(request).await.unwrap_or_else(|never| match never {});
        // The error that failed a request is on its response instead of among the reports...
        if let Some(handled) = response
            .extensions()
            .get::<Handled>()
            .filter(|handled| handled.reported)
        {
            self.reports().push(Arc::clone(&handled.error));
        }

        // The session keeps the user from here on, so logging out works...
        let started = response
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .any(|value| value.as_bytes().starts_with(session_cookie.as_bytes()));
        if started && logs_in {
            *self.login() = None;
        }

        response
    }
}

fn router(application: &Application, visits: Arc<Visits>) -> axum::Router {
    let inner = application.router().clone();
    let session_cookie = format!("{}=", application.config().session.cookie);

    axum::Router::new().fallback_service(tower::service_fn(move |mut request: http::Request<Body>| {
        let visit = take_visit(request.headers_mut());
        let served = visits.of(visit.as_deref());
        let answer = served.answer(inner.clone(), request, session_cookie.clone());

        async {
            // Finish a request that the browser gives up, or it could stop in the middle of a transaction...
            // The test's runtime owns the task, so whatever still runs stops before the next test starts...
            match tokio::spawn(answer).await {
                Ok(response) => Ok::<_, Infallible>(response),
                Err(error) => match error.try_into_panic() {
                    Ok(panic) => std::panic::resume_unwind(panic),
                    // The runtime is stopping, and this task stops with it...
                    Err(_) => std::future::pending().await,
                },
            }
        }
    }))
}
