use std::fmt;
use std::future::{Future, IntoFuture};
use std::panic::Location;
use std::pin::Pin;

use serde_json::{Map, Value, json};

use super::page::Page;
use super::server::Browser;
use super::steps::{Unrun, call};
use crate::foundation::Application;

/// A page to visit, from [`Application::visit`].
///
/// Its own methods sign in a user or add cookies for this visit only. The steps of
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
    login: Option<Map<String, Value>>,
    cookies: Vec<(String, String)>,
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
            login: None,
            cookies: Vec::new(),
            unrun: Unrun::new(call("visit", &[url]), Location::caller()),
        }
    }

    /// Visit the page signed in as `user`.
    ///
    /// Laravel logs the user in to the first session that the browser starts, as
    /// [`Auth::login`](crate::auth::Auth::login) does. The user stays signed in through that
    /// session, so logging out in the browser signs the user out.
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
    /// The browser sends the cookie to the page's host, or to `SESSION_DOMAIN` and its subdomains when
    /// the host is one of them.
    ///
    /// The application reads the given value whether or not its middleware decrypts cookies, as with
    /// [`TestRequest::cookie`](crate::testing::TestRequest::cookie).
    pub fn cookie(mut self, name: &str, value: impl AsRef<str>) -> Self {
        self.cookies.push((name.to_owned(), value.as_ref().to_owned()));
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

        let page = Page {
            context: Browser::new_context(&self.application).await,
            application: self.application,
        };

        if let Some(login) = self.login {
            page.context.login(login);
        }
        for (name, value) in &self.cookies {
            if let Err(failure) = page.context.cookie(name, value, &self.url).await {
                page.fail(&title, location, failure).await;
            }
        }
        if let Err(failure) = page.context.open(&self.url).await {
            page.fail(&title, location, failure).await;
        }

        page
    }
}

impl IntoFuture for PendingPage {
    type Output = Page;
    type IntoFuture = Pin<Box<dyn Future<Output = Page> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(self.open())
    }
}
