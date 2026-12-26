use std::fmt;
use std::future::{Future, IntoFuture};
use std::panic::Location;
use std::pin::Pin;

use ::url::{Host, Url};
use laravel_core::auth::CredentialsInternals;
use serde_json::{Map, Value, json};

use super::chrome::{Failure, color_scheme};
use super::city::City;
use super::device::Device;
use super::page::Page;
use super::server::{Browser, BrowserContext};
use super::site::{Site, is_within};
use super::steps::{Unrun, call};
use crate::foundation::Application;

const GENERATION_LENGTH: usize = 20;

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
    device: Option<Device>,
    is_dark: bool,
    geolocation: Option<(f64, f64)>,
    locale: Option<String>,
    timezone: Option<String>,
    user_agent: Option<String>,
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
            device: None,
            is_dark: false,
            geolocation: None,
            locale: None,
            timezone: None,
            user_agent: None,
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
        let password = user.auth_password().map_or("", |hash| hash.as_str()).as_bytes();
        let two_factor = match user.two_factor() {
            Some(credentials) => credentials.identity(),
            None => generation(user).unwrap_or_default().as_bytes(),
        };
        let stored = json!({
            "id": user.auth_id(),
            "fingerprint": crate::crypt::hmac::sign(encrypter.key(), [password, two_factor]),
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

    /// Visit the page on `device`, with its screen size, pixel ratio, touch, and mobile mode.
    ///
    /// Tabs that open later in the visit are on the same device. The browser keeps its own user agent,
    /// unless [`user_agent`](Self::user_agent) chooses another.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// use laravel::testing::Device;
    ///
    /// # async fn test(app: Application) {
    /// app.visit("/").on(Device::IPhone15).assert_see("Menu").await;
    /// # }
    /// ```
    pub fn on(mut self, device: Device) -> Self {
        self.device = Some(device);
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

    /// Visit the page from `city`, with its position, time zone, and language.
    ///
    /// To change one of them, call [`geolocation`](Self::geolocation), [`timezone`](Self::timezone), or
    /// [`locale`](Self::locale) after this method:
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// use laravel::testing::City;
    ///
    /// # async fn test(app: Application) {
    /// app.visit("/stores").from(City::Tokyo).locale("en-US").assert_see("Shibuya").await;
    /// # }
    /// ```
    pub fn from(mut self, city: City) -> Self {
        self.geolocation = Some(city.position());
        self.timezone = Some(city.timezone().to_owned());
        self.locale = Some(city.locale().to_owned());
        self
    }

    /// Visit the page from the position at `latitude` and `longitude`, in degrees.
    ///
    /// The browser shares the position with every page of the visit, without asking the user. In
    /// other visits, a page that asks for it is denied. Browsers share a position only over `https`
    /// or on `localhost` and its subdomains.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(app: Application) {
    /// app.visit("/stores").geolocation(38.7223, -9.1393).assert_see("Lisbon").await;
    /// # }
    /// ```
    pub fn geolocation(mut self, latitude: f64, longitude: f64) -> Self {
        self.geolocation = Some((latitude, longitude));
        self
    }

    /// Visit the page in the language `locale`, such as `pt-BR` or `pt_BR`, instead of `en-US`.
    ///
    /// The browser asks for this language in the `Accept-Language` header, and JavaScript formats
    /// numbers and dates for it. Tabs that open later in the visit use it too.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(app: Application) {
    /// app.visit("/").locale("pt-BR").assert_see("Bem-vindo").await;
    /// # }
    /// ```
    pub fn locale(mut self, locale: &str) -> Self {
        self.locale = Some(locale.replace('_', "-"));
        self
    }

    /// Visit the page in the time zone `timezone`, such as `Asia/Tokyo`, instead of `UTC`.
    ///
    /// This changes the browser's time zone, and leaves the application's own as it is. Tabs that open
    /// later in the visit use it too.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(app: Application) {
    /// app.visit("/events/1").timezone("Asia/Tokyo").assert_see("9:00 PM").await;
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when `timezone` isn't the name of a time zone.
    #[track_caller]
    pub fn timezone(mut self, timezone: &str) -> Self {
        // Chrome keeps the old time zone when it doesn't know the name, without an error...
        let known = jiff::tz::TimeZone::get(timezone)
            .unwrap_or_else(|_| panic!("`{timezone}` isn't a valid time zone, such as `Asia/Tokyo`"));
        self.timezone = known.iana_name().map(str::to_owned);
        self
    }

    /// Visit the page with `user_agent` as the browser's user agent.
    ///
    /// The browser sends it in the `User-Agent` header, and JavaScript reads it from
    /// `navigator.userAgent`. Tabs that open later in the visit use it too.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(app: Application) {
    /// app.visit("/").user_agent("Googlebot/2.1").assert_dont_see("Install our app").await;
    /// # }
    /// ```
    pub fn user_agent(mut self, user_agent: &str) -> Self {
        self.user_agent = Some(user_agent.to_owned());
        self
    }

    fn emulation(&self) -> Vec<(&'static str, Value)> {
        let mut emulation = Vec::new();
        if self.is_dark {
            emulation.push(("Emulation.setEmulatedMedia", color_scheme("dark")));
        }
        if let Some((latitude, longitude)) = self.geolocation {
            let position = json!({ "latitude": latitude, "longitude": longitude, "accuracy": 0 });
            emulation.push(("Emulation.setGeolocationOverride", position));
        }
        if let Some(timezone) = &self.timezone {
            emulation.push(("Emulation.setTimezoneOverride", json!({ "timezoneId": timezone })));
        }
        if let Some(locale) = &self.locale {
            emulation.push(("Emulation.setLocaleOverride", json!({ "locale": locale })));
        }
        if self.locale.is_some() || self.user_agent.is_some() {
            // Chrome keeps its own user agent when this one is empty...
            let mut agent = json!({ "userAgent": self.user_agent.as_deref().unwrap_or_default() });
            if let Some(locale) = &self.locale {
                agent["acceptLanguage"] = locale.as_str().into();
            }
            emulation.push(("Emulation.setUserAgentOverride", agent));
        }

        emulation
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
            application: self.application.clone(),
        };

        if let Err(failure) = self.load(&page.context, &url).await {
            page.fail(&title, location, failure).await;
        }

        page
    }

    async fn load(&self, context: &BrowserContext, url: &str) -> Result<(), Failure> {
        if let Some(login) = &self.login {
            context.login(login.clone());
        }

        let session_domain = self.application.config().session.domain.as_deref();
        let domain = session_domain.and_then(|domain| cookie_domain(domain, url));
        for (name, value) in &self.cookies {
            context.cookie(name, value, url, domain.as_deref()).await?;
        }

        if let Some(device) = self.device {
            context.driver.become_device(device).await?;
        }
        if self.geolocation.is_some() {
            context.driver.grant_geolocation().await?;
        }
        for (method, params) in self.emulation() {
            context.driver.emulate(method, params).await?;
        }

        context.driver.open(url).await
    }
}

/// Return what turning off two-factor authentication leaves at the start of the user's remember token.
fn generation<U: crate::auth::Authenticatable>(user: &U) -> Option<&str> {
    let (generation, _) = user.remember_token()?.split_once(':')?;

    (generation.len() == GENERATION_LENGTH).then_some(generation)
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
