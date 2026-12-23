use std::convert::Infallible;
use std::net::{Ipv4Addr, SocketAddr};
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use ::url::{Position, Url};
use axum::body::Body;
use axum::response::Response;
use axum::serve::ListenerExt as _;
use http::header;
use serde_json::{Map, Value, json};
use tokio::net::TcpListener;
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
/// The ports where Chrome sends every host to the test's server, from its `--host-resolver-rules`.
const PORTS: RangeInclusive<u16> = 63000..=63999;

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
    app_url: Option<Url>,
    /// The hosts of the application's domain routes, such as `{account}.example.com`.
    domains: Vec<String>,
    session_domain: Option<String>,
    visits: Arc<Visits>,
    stop: Option<oneshot::Sender<()>>,
    slot: Slot,
}

impl Host {
    async fn start(application: &Application) -> Self {
        let slot = Slot::lease().await;

        let listener = bind()
            .await
            .unwrap_or_else(|error| panic!("the browser test server couldn't bind a port: {error}"));
        let address = listener.local_addr().expect("a bound listener has an address");
        let mut origin = Url::parse(&format!("http://{address}")).expect("a socket address makes a valid URL");

        let config = application.config();
        let app_url = Url::parse(&config.app.url).ok();
        let session_domain = config
            .session
            .domain
            .as_ref()
            .map(|domain| domain.trim_start_matches('.').to_ascii_lowercase());
        let mut domains: Vec<String> = application
            .routes()
            .iter()
            .filter_map(|route| route.domain.clone())
            .collect();
        domains.sort_unstable();
        domains.dedup();
        // The site can share cookies with its subdomains only from its own host...
        if (!domains.is_empty() || session_domain.is_some())
            && let Some(host) = app_url.as_ref().and_then(Url::domain)
        {
            origin
                .set_host(Some(host))
                .expect("a URL's host is valid in another URL");
        }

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

        Self {
            origin,
            app_url,
            domains,
            session_domain,
            visits,
            stop: Some(stop),
            slot,
        }
    }

    /// Return where the test's server serves `url`, or `None` for a URL of another site.
    fn origin_of(&self, url: &Url) -> Option<Url> {
        let app_url = self.app_url.as_ref()?;
        if url.origin() == app_url.origin() {
            return Some(self.origin.clone());
        }

        let host = url.domain()?;
        let is_served = url.scheme() == app_url.scheme()
            && url.port_or_known_default() == app_url.port_or_known_default()
            && (app_url.domain().is_some_and(|parent| is_within(host, parent))
                || self.domains.iter().any(|domain| matches(domain, host)));
        let mut origin = self.origin.clone();

        (is_served && origin.set_host(Some(host)).is_ok()).then_some(origin)
    }

    /// The cookies that tell `visit` apart on each host, as far as the browser lets hosts share one.
    fn visit_cookies(&self, visit: usize) -> Vec<Value> {
        let parents = self
            .domains
            .iter()
            // The end of a domain that no parameter is part of, such as `example.com` in `{account}.example.com`...
            .map(|domain| domain.rsplit('}').next().unwrap_or_default().trim_start_matches('.'))
            .chain(self.app_url.as_ref().and_then(Url::domain))
            .filter(|parent| !parent.is_empty());

        std::iter::once(visit_cookie(visit, "url", self.origin.as_str()))
            .chain(parents.map(|parent| visit_cookie(visit, "domain", &format!(".{parent}"))))
            .collect()
    }
}

fn visit_cookie(visit: usize, scope: &str, value: &str) -> Value {
    json!({ "name": VISIT_COOKIE, "value": visit.to_string(), scope: value, "path": "/", "httpOnly": true })
}

/// Bind a port that Chrome sends every host to, or any other when none is free.
async fn bind() -> std::io::Result<TcpListener> {
    // Start anywhere, so tests that run at once rarely try the same ports...
    let first = getrandom::u32().unwrap_or_default() as usize % PORTS.len();
    for port in PORTS.cycle().skip(first).take(PORTS.len()) {
        if let Ok(listener) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
            return Ok(listener);
        }
    }

    TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await
}

/// Return whether `host` is `parent` or one of its subdomains.
fn is_within(host: &str, parent: &str) -> bool {
    host.strip_suffix(parent)
        .is_some_and(|subdomain| subdomain.is_empty() || subdomain.ends_with('.'))
}

/// Return whether `host` matches the domain of a route, such as `{account}.example.com`.
fn matches(domain: &str, host: &str) -> bool {
    let mut labels = host.split('.');

    domain.split('.').all(|label| {
        labels
            .next()
            .is_some_and(|value| label.starts_with('{') || label.eq_ignore_ascii_case(value))
    }) && labels.next().is_none()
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
        driver.set_cookies(&host.visit_cookies(visit)).await?;

        Ok(driver)
    }

    pub(super) async fn open(&self, url: &str) -> Result<(), Failure> {
        let url = self.resolve(url);
        if let Some(url) = self
            .on_server(&url)
            .filter(|url| url.origin() != self.host.origin.origin())
        {
            let cookie = visit_cookie(self.visit, "url", url.as_str());
            self.driver.set_cookies(&[cookie]).await?;
        }

        self.driver.open(&url).await
    }

    fn resolve(&self, url: &str) -> String {
        let (origin, path) = match Url::parse(url) {
            Ok(absolute) => match self.host.origin_of(&absolute) {
                Some(origin) => (origin, absolute[Position::BeforePath..].to_owned()),
                None => return url.to_owned(),
            },
            Err(_) => (self.host.origin.clone(), url.to_owned()),
        };

        origin.join(&path).map_or(path, String::from)
    }

    /// Parse `url` when it's on the test's server, whatever its host.
    fn on_server(&self, url: &str) -> Option<Url> {
        Url::parse(url).ok().filter(|url| url.port() == self.host.origin.port())
    }

    pub(super) fn login(&self, session: Map<String, Value>) {
        *self.served.login() = Some(session);
    }

    /// Set a cookie for a visit to `url`, on the hosts that the application's own cookies would reach.
    pub(super) async fn cookie(&self, name: &str, value: &str, url: &str) -> Result<(), Failure> {
        // The `cookie` crate encodes only whole cookies, so take the value from one...
        let encoded = cookie::Cookie::new(name, value).encoded().to_string();
        let encoded = encoded.split_once('=').map_or("", |(_, value)| value);

        let url = self
            .on_server(&self.resolve(url))
            .unwrap_or_else(|| self.host.origin.clone());
        let mut cookie = json!({ "name": name, "value": encoded, "url": url.as_str() });
        if let Some(domain) = &self.host.session_domain
            && url.domain().is_some_and(|host| is_within(host, domain))
        {
            cookie["domain"] = format!(".{domain}").into();
        }

        self.driver.set_cookies(&[cookie]).await?;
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

/// Let the browser keep the `Secure` cookies of an application whose `APP_URL` is `https`.
///
/// The test's server speaks HTTP, where Chrome drops them on every host but this machine's own.
fn keep_secure_cookies(host: Option<&http::HeaderValue>, response: &mut Response) {
    let host = host.and_then(|host| host.to_str().ok()).unwrap_or_default();
    let host = host.split(':').next().unwrap_or_default();
    if host == Ipv4Addr::LOCALHOST.to_string() || is_within(host, "localhost") {
        return;
    }

    if let header::Entry::Occupied(mut cookies) = response.headers_mut().entry(header::SET_COOKIE) {
        for cookie in cookies.iter_mut() {
            let Ok(text) = cookie.to_str() else {
                continue;
            };
            let kept: Vec<&str> = text
                .split("; ")
                .filter(|part| !part.eq_ignore_ascii_case("secure"))
                .collect();
            *cookie = kept.join("; ").parse().expect("part of a header is a valid header");
        }
    }
}

fn router(application: &Application, visits: Arc<Visits>) -> axum::Router {
    let inner = application.router().clone();
    let session_cookie = format!("{}=", application.config().session.cookie);

    axum::Router::new().fallback_service(tower::service_fn(move |mut request: http::Request<Body>| {
        let visit = take_visit(request.headers_mut());
        let served = visits.of(visit.as_deref());
        let host = request.headers().get(header::HOST).cloned();
        let answer = served.answer(inner.clone(), request, session_cookie.clone());

        async move {
            // Finish a request that the browser gives up, or it could stop in the middle of a transaction...
            // The test's runtime owns the task, so whatever still runs stops before the next test starts...
            match tokio::spawn(answer).await {
                Ok(mut response) => {
                    keep_secure_cookies(host.as_ref(), &mut response);

                    Ok::<_, Infallible>(response)
                }
                Err(error) => match error.try_into_panic() {
                    Ok(panic) => std::panic::resume_unwind(panic),
                    // The runtime is stopping, and this task stops with it...
                    Err(_) => std::future::pending().await,
                },
            }
        }
    }))
}
