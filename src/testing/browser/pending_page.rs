use std::fmt;
use std::future::{Future, IntoFuture};
use std::panic::Location;
use std::pin::Pin;

use ::url::{Host, Url};
use serde_json::{Map, Value, json};

use super::page::Page;
use super::server::Browser;
use super::site::{Site, is_within};
use super::steps::{Unrun, call};
use crate::foundation::Application;

/// A page to visit, from [`Application::visit`].
///
/// Its own methods set up this visit only, such as signing in a user or adding cookies. The steps of
/// [`InteractsWithBrowser`](super::InteractsWithBrowser) chain after them. Awaiting the chain opens
/// the page, runs the steps, and returns the [`Page`]:
///
/// ```no_run
/// # use laravel::testing::prelude::*;
/// # async fn test(app: Application) {
/// let page = app.visit("/").cookie("theme", "dark").assert_see("Dark mode").await;
/// # }
/// ```
#[must_use = "a visit does nothing unless awaited"]
pub struct PendingPage {
    pub(super) application: Application,
    url: String,
    host: Option<Host>,
    login: Option<Map<String, Value>>,
    cookies: Vec<(String, String)>,
    is_dark: bool,
    unrun: Unrun,
}

impl fmt::Debug for PendingPage {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("PendingPage")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

impl PendingPage {
    #[track_caller]
    pub(super) fn new(application: Application, url: &str) -> Self {
        Self {
            application,
            url: url.to_owned(),
            host: None,
            login: None,
            cookies: Vec::new(),
            is_dark: false,
            unrun: Unrun::new(call("visit", &[url]), Location::caller()),
        }
    }

    /// Visit the page signed in as `user`.
    ///
    /// Laravel logs the user in to the first session that the browser starts, as
    /// [`Auth::login`](crate::auth::Auth::login) does. The user stays signed in through that
    /// session, so logging out in the browser signs the user out. Each host has its own session,
    /// unless `SESSION_DOMAIN` covers them.
    ///
    /// # Panics
    ///
    /// Panics when the application has no encryption key, because the key signs the session's login.
    #[track_caller]
    pub fn acting_as<U: crate::auth::Authenticatable>(mut self, user: &U) -> Self {
        let encrypter = self
            .application
            .encrypter()
            .unwrap_or_else(|error| panic!("`acting_as` signs the user's session with `APP_KEY`: {error}"));
        // Match the session format that `Auth::login` stores...
        let password = user.auth_password().map_or("", |hash| hash.as_str());
        let stored = json!({
            "id": user.auth_id(),
            "fingerprint": crate::crypt::hmac::sign(encrypter.key(), [password]),
        });
        self.login = Some(Map::from_iter([("_auth.web".to_owned(), stored)]));
        self
    }

    /// Visit the page with a cookie that has a plain-text value.
    ///
    /// The browser keeps the cookie on the host that the visit opens on, or shares it with every
    /// host that `SESSION_DOMAIN` covers.
    ///
    /// The application reads the given value whether or not its middleware decrypts cookies, as with
    /// [`TestRequest::cookie`](crate::testing::TestRequest::cookie).
    pub fn cookie(mut self, name: &str, value: impl AsRef<str>) -> Self {
        self.cookies.push((name.to_owned(), value.as_ref().to_owned()));
        self
    }

    /// Open the visit's paths on `host` instead of `APP_URL`'s host, with the same scheme and port.
    ///
    /// The application answers there too, even when no domain route names the host:
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(app: Application) {
    /// app.visit("/users").host("admin.example.com").assert_see("Users").await;
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when `host` isn't a host name or an IP address, such as when it has a scheme or port.
    #[track_caller]
    pub fn host(mut self, host: &str) -> Self {
        let host =
            Host::parse(host).unwrap_or_else(|_| panic!("`{host}` isn't a valid host, such as `admin.example.com`"));
        self.host = Some(host);
        self
    }

    /// Visit the page in dark mode, so `prefers-color-scheme: dark` matches from the first load.
    ///
    /// Tabs that open later in the visit are dark too. Other visits stay in light mode.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(app: Application) {
    /// app.visit("/").in_dark_mode().assert_see("Switch to light mode").await;
    /// # }
    /// ```
    pub fn in_dark_mode(mut self) -> Self {
        self.is_dark = true;
        self
    }

    pub(super) async fn open(mut self) -> Page {
        let (title, location) = self.unrun.start();

        if let Err(error) = self.application.boot().await {
            panic!("{error}\n\nat {location}");
        }
        if let Err(problems) = self.application.check_auth_pages() {
            panic!("{problems}");
        }

        let site = Site::new(&self.application, self.host.as_ref());
        let url = site.resolve(&self.url);
        let page = Page {
            context: Browser::new_context(&self.application, site).await,
            application: self.application,
        };

        if let Some(login) = self.login {
            page.context.login(login);
        }
        let session_domain = page.application.config().session.domain.as_deref();
        let domain = session_domain.and_then(|domain| cookie_domain(domain, &url));
        for (name, value) in &self.cookies {
            if let Err(failure) = page.context.cookie(name, value, &url, domain.as_deref()).await {
                page.fail(&title, location, failure).await;
            }
        }
        if self.is_dark
            && let Err(failure) = page.context.driver.set_dark_mode().await
        {
            page.fail(&title, location, failure).await;
        }
        if let Err(failure) = page.context.driver.open(&url).await {
            page.fail(&title, location, failure).await;
        }

        page
    }
}

/// Return the domain that shares a cookie of the page at `url`, when `session_domain` covers its host.
fn cookie_domain(session_domain: &str, url: &str) -> Option<String> {
    let domain = session_domain.trim_start_matches('.').to_ascii_lowercase();
    let url = Url::parse(url).ok()?;

    // Chrome shares the cookie with subdomains only when its domain starts with a dot...
    is_within(url.domain()?, &domain).then(|| format!(".{domain}"))
}

impl IntoFuture for PendingPage {
    type Output = Page;
    type IntoFuture = Pin<Box<dyn Future<Output = Page> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.open())
    }
}
