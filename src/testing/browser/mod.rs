//! Browser tests: open the application in a real browser, use it, and check what it shows.

mod driver;
mod server;

use std::fmt;
use std::future::{Future, IntoFuture};
use std::io::Write as _;
use std::panic::Location;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use serde::Serialize;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use self::driver::Failure;
use self::server::Browser;
use crate::foundation::Application;
use crate::routing::{HandlerId, RouteHandler};
use crate::url::RouteParams;

/// How long assertions and element lookups retry before they fail.
const TIMEOUT: Duration = Duration::from_secs(5);
/// How long to wait between two attempts of a step that retries.
const POLL: Duration = Duration::from_millis(25);
/// How long `type_slowly` waits between two characters.
const TYPING_DELAY: Duration = Duration::from_millis(100);
/// How many lines of the accessibility snapshot a failure report shows.
const SNAPSHOT_LINES: usize = 120;

/// Browser tests open the application in a real browser.
///
/// ```no_run
/// use laravel::testing::prelude::*;
///
/// # async fn test(app: Application) {
/// app.visit("/login")
///     .await
///     .fill("email", "taylor@example.com")
///     .fill("password", "password")
///     .press("Sign in")
///     .assert_path_is("/dashboard")
///     .assert_see("Welcome back")
///     .await;
/// # }
/// ```
impl Application {
    /// Visit a page of the application in a browser.
    ///
    /// Awaiting the visit serves the application on a free port of `127.0.0.1`, starts a
    /// browser, and opens the page. A path, and a URL on `APP_URL`'s origin, go to that server.
    /// Other URLs open as they are. The pages a test visits share one browser and its cookies.
    ///
    /// The browser's requests reach the test's application, so they see the rows the test
    /// created, the fakes it swapped in, and its clock.
    ///
    /// Browser tests need [`agent-browser`](https://github.com/vercel-labs/agent-browser) and
    /// Chrome, which `npm i -g agent-browser && agent-browser install` installs. Set
    /// `BROWSER_HEADED=true` to watch the browser, and `BROWSER_DEBUG=true` to also keep it open
    /// on a failure until you press Enter.
    #[track_caller]
    pub fn visit(&self, url: impl AsRef<str>) -> PendingPage {
        PendingPage {
            application: self.clone(),
            url: url.as_ref().to_owned(),
            login: None,
            cookies: Vec::new(),
            location: Location::caller(),
        }
    }
}

/// A page to visit, from [`Application::visit`].
///
/// Its methods sign in a user or add cookies. Awaiting it opens the page and returns a [`Page`].
#[must_use = "a visit does nothing unless awaited"]
pub struct PendingPage {
    application: Application,
    url: String,
    login: Option<Map<String, Value>>,
    cookies: Vec<(String, String)>,
    location: &'static Location<'static>,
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
    /// Visit the page signed in as `user`.
    ///
    /// The browser's first request that starts a session gets a session with the user logged
    /// in, as [`Auth::login`](crate::auth::Auth::login) stores it. The user stays signed in
    /// through that session, so logging out in the browser signs the user out.
    ///
    /// # Panics
    ///
    /// Panics when the application has no encryption key, which signs the session's login.
    #[track_caller]
    pub fn acting_as<U: crate::auth::Authenticatable>(mut self, user: &U) -> Self {
        let encrypter = self
            .application
            .encrypter()
            .unwrap_or_else(|error| panic!("`acting_as` signs the user's session with `APP_KEY`: {error}"));
        let (key, value) = crate::auth::__login_session(user, encrypter);
        self.login.get_or_insert_with(Map::new).insert(key.to_owned(), value);
        self
    }

    /// Visit the page with a cookie, which the application reads as `value` even when its
    /// middleware decrypts cookies, as [`TestRequest::cookie`](super::TestRequest::cookie) does.
    pub fn cookie(mut self, name: &str, value: impl AsRef<str>) -> Self {
        self.cookies.push((name.to_owned(), value.as_ref().to_owned()));
        self
    }

    async fn open(self) -> Page {
        if let Err(error) = self.application.boot().await {
            panic!("{error}\n\nat {}", self.location);
        }
        if let Err(problems) = self.application.check_auth_pages() {
            panic!("{problems}");
        }

        let browser = Browser::of(&self.application).await;
        let page = Page {
            application: self.application.clone(),
            browser,
            steps: Mutex::new(Vec::new()),
        };
        let title = format!("visit({:?})", self.url);
        let deadline = Instant::now() + TIMEOUT;

        if let Some(login) = self.login {
            *lock(&page.browser.served.login) = Some(login);
        }
        for (name, value) in self.cookies {
            let encoded = cookie::Cookie::new(name.as_str(), value.as_str()).encoded().to_string();
            let encoded = encoded.split_once('=').map_or("", |(_, value)| value);
            let origin = page.browser.origin.as_str();
            if let Err(failure) = page
                .browser
                .session
                .run(&["cookies", "set", &name, encoded, "--url", origin], deadline)
                .await
            {
                page.fail(&title, self.location, failure).await;
            }
            lock(&page.browser.served.cookies).push((name, value));
        }

        let url = page.browser.resolve(&self.application, &self.url);
        if let Err(failure) = page.browser.session.run(&["open", &url], deadline).await {
            page.fail(&title, self.location, failure).await;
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

/// A page open in the test's browser, from awaiting [`Application::visit`].
///
/// Its methods queue steps, such as clicking a button or asserting a text, and return the page,
/// so steps chain. Awaiting the page runs its steps in order and returns it, ready for more:
///
/// ```no_run
/// # use laravel::testing::prelude::*;
/// # async fn test(app: Application) {
/// let page = app.visit("/cart").await;
///
/// let page = page.click("Add to cart").assert_see_in("#cart", "1 item").await;
///
/// let total = page.text("#total").await;
/// # }
/// ```
///
/// # Elements
///
/// A selector finds elements by the first of these rules that applies:
///
/// - A string that looks like CSS, such as `#total`, `.alert`, or `input[type=email]`, is CSS.
/// - `@name` finds elements whose `data-test` or `data-testid` attribute is `name`.
/// - Otherwise, the elements whose `id` is the string, then the ones whose `name` is, then the
///   ones whose visible text is exactly the string, such as a button's label.
///
/// When several elements match, a step uses the first one it can, such as the first visible and
/// enabled one for a click. [`press`](Self::press) prefers buttons and links.
///
/// # Waiting
///
/// Assertions, and the lookup of the element a step uses, retry for up to 5 seconds, so a step
/// waits for content that a script or a slow response adds. Steps that change the page, such as
/// [`click`](Self::click), [`press`](Self::press), and [`navigate`](Self::navigate), run once,
/// so a slow page can't make them run twice. After a click, the page waits for any navigation the
/// click started.
///
/// # Panics
///
/// Awaiting the page panics on the first step that fails. The message shows the step, why it
/// failed, the page's URL, its console and JavaScript errors, errors the application reported
/// while serving the browser, a screenshot's path, and the page's accessibility tree.
pub struct Page {
    application: Application,
    browser: Arc<Browser>,
    steps: Mutex<Vec<Step>>,
}

impl fmt::Debug for Page {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Page")
            .field("origin", &self.browser.origin.as_str())
            .finish_non_exhaustive()
    }
}

struct Step {
    title: String,
    location: &'static Location<'static>,
    kind: Kind,
}

enum Kind {
    /// A check in the page's script, which retries until it passes.
    Check { operation: &'static str, args: Value },
    /// A script whose value must equal `expected`, which retries until it does.
    Script { script: String, expected: Value },
    /// A check of the console's messages or the page's errors, which only accumulate.
    Console { errors: bool },
    /// An action on an element. Every action waits for its element. An action that `retries`
    /// also runs again until it succeeds, so it must be harmless to repeat, such as a fill.
    Act {
        target: Target,
        action: Action,
        retries: bool,
    },
    /// An action on the whole page, which runs once.
    Browse(Browse),
}

struct Target {
    selector: String,
    value: Option<String>,
    need: &'static str,
    press: bool,
}

impl Target {
    fn new(selector: &str, need: &'static str) -> Self {
        Self {
            selector: selector.to_owned(),
            value: None,
            need,
            press: false,
        }
    }
}

enum Action {
    Click { right: bool },
    Fill(String),
    TypeSlowly(String),
    Append(String),
    Select(Vec<String>),
    Check(bool),
    Attach(Vec<String>),
    Hover,
    Drag(Target),
    Keys(Vec<String>),
}

enum Browse {
    Navigate(String),
    Back,
    Forward,
    Refresh,
    Resize(u32, u32),
}

/// One value or several, for [`Page::select`] and [`Page::keys`], such as `"Enter"` or
/// `["ArrowDown", "Enter"]`.
pub trait OneOrMany {
    /// The values, in order.
    fn into_values(self) -> Vec<String>;
}

impl OneOrMany for &str {
    fn into_values(self) -> Vec<String> {
        vec![self.to_owned()]
    }
}

impl OneOrMany for String {
    fn into_values(self) -> Vec<String> {
        vec![self]
    }
}

impl OneOrMany for &String {
    fn into_values(self) -> Vec<String> {
        vec![self.clone()]
    }
}

impl<const N: usize> OneOrMany for [&str; N] {
    fn into_values(self) -> Vec<String> {
        self.iter().map(|&value| value.to_owned()).collect()
    }
}

impl OneOrMany for &[&str] {
    fn into_values(self) -> Vec<String> {
        self.iter().map(|&value| value.to_owned()).collect()
    }
}

impl OneOrMany for Vec<&str> {
    fn into_values(self) -> Vec<String> {
        self.into_iter().map(str::to_owned).collect()
    }
}

impl OneOrMany for Vec<String> {
    fn into_values(self) -> Vec<String> {
        self
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Run `attempt` until it succeeds or the deadline passes, and return its last result.
async fn retry<T, F, Fut>(deadline: Instant, mut attempt: F) -> Result<T, Failure>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, Failure>>,
{
    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(failure) if Instant::now() >= deadline => return Err(failure),
            Err(_) => tokio::time::sleep(POLL).await,
        }
    }
}

/// A script as Pest's `assertScript` takes it: an expression, a function, or a body that
/// starts with `return`.
fn script(source: &str) -> String {
    let trimmed = source.trim();
    let is_function = trimmed.starts_with("function")
        || trimmed.starts_with("async ")
        || trimmed.split_once("=>").is_some_and(|(parameters, _)| {
            let parameters = parameters.trim();
            parameters.starts_with('(') && parameters.ends_with(')')
                || parameters.chars().all(|c| c.is_alphanumeric() || c == '_' || c == '$')
        });

    if trimmed.starts_with("return ") || trimmed == "return" {
        format!("(async function () {{ {trimmed} }})()")
    } else if is_function {
        format!("({trimmed})()")
    } else {
        trimmed.to_owned()
    }
}

/// Steps that check what the page shows. Each retries until it passes or 5 seconds pass.
impl Page {
    #[track_caller]
    fn then(self, title: String, kind: Kind) -> Self {
        lock(&self.steps).push(Step {
            title,
            location: Location::caller(),
            kind,
        });
        self
    }

    #[track_caller]
    fn expect(self, title: String, operation: &'static str, args: Value) -> Self {
        self.then(title, Kind::Check { operation, args })
    }

    /// Assert that the page's title is `title`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_title(self, title: &str) -> Self {
        self.expect(format!("assert_title({title:?})"), "title", json!([title]))
    }

    /// Assert that the page's title contains `text`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_title_contains(self, text: &str) -> Self {
        self.expect(
            format!("assert_title_contains({text:?})"),
            "titleContains",
            json!([text]),
        )
    }

    /// Assert that the page shows `text` in a visible element. The text matches without regard to
    /// letter case or extra whitespace.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_see(self, text: &str) -> Self {
        self.expect(format!("assert_see({text:?})"), "see", json!([text]))
    }

    /// Assert that no visible element shows `text`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_dont_see(self, text: &str) -> Self {
        self.expect(format!("assert_dont_see({text:?})"), "dontSee", json!([text]))
    }

    /// Assert that an element matching `selector` shows `text`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_see_in(self, selector: &str, text: &str) -> Self {
        self.expect(
            format!("assert_see_in({selector:?}, {text:?})"),
            "seeIn",
            json!([selector, text]),
        )
    }

    /// Assert that no element matching `selector` contains `text`, visible or not.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_dont_see_in(self, selector: &str, text: &str) -> Self {
        self.expect(
            format!("assert_dont_see_in({selector:?}, {text:?})"),
            "dontSeeIn",
            json!([selector, text]),
        )
    }

    /// Assert that the element matching `selector` contains some text.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_see_anything_in(self, selector: &str) -> Self {
        self.expect(
            format!("assert_see_anything_in({selector:?})"),
            "seeAnythingIn",
            json!([selector]),
        )
    }

    /// Assert that the element matching `selector` contains no text.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_see_nothing_in(self, selector: &str) -> Self {
        self.expect(
            format!("assert_see_nothing_in({selector:?})"),
            "seeNothingIn",
            json!([selector]),
        )
    }

    /// Assert that exactly `count` elements match `selector`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_count(self, selector: &str, count: usize) -> Self {
        self.expect(
            format!("assert_count({selector:?}, {count})"),
            "count",
            json!([selector, count]),
        )
    }

    /// Assert that a JavaScript expression evaluates to `expected`, compared as JSON.
    ///
    /// The script may be an expression, such as `document.title`, a function, or a body that
    /// starts with `return`. A promise is awaited.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(page: laravel::testing::Page) {
    /// page.assert_script("window.cart.items.length", 2)
    ///     .assert_script("document.body.classList.contains('dark')", true)
    ///     .await;
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when `expected` can't be serialized as JSON.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_script(self, expression: &str, expected: impl Serialize) -> Self {
        let expected = serde_json::to_value(expected).expect("the expected value should serialize");
        self.then(
            format!("assert_script({expression:?}, {expected})"),
            Kind::Script {
                script: script(expression),
                expected,
            },
        )
    }

    /// Assert that the page's HTML contains `code`, as the browser serializes it.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_source_has(self, code: &str) -> Self {
        self.expect(format!("assert_source_has({code:?})"), "sourceHas", json!([code]))
    }

    /// Assert that the page's HTML doesn't contain `code`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_source_missing(self, code: &str) -> Self {
        self.expect(
            format!("assert_source_missing({code:?})"),
            "sourceMissing",
            json!([code]),
        )
    }

    /// Assert that the HTML inside the element matching `selector` contains `code`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_source_in_has(self, selector: &str, code: &str) -> Self {
        self.expect(
            format!("assert_source_in_has({selector:?}, {code:?})"),
            "sourceInHas",
            json!([selector, code]),
        )
    }

    /// Assert that the HTML inside the element matching `selector` doesn't contain `code`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_source_in_missing(self, selector: &str, code: &str) -> Self {
        self.expect(
            format!("assert_source_in_missing({selector:?}, {code:?})"),
            "sourceInMissing",
            json!([selector, code]),
        )
    }

    /// Assert that a visible element matches `link`, such as a link's text.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_see_link(self, link: &str) -> Self {
        self.expect(format!("assert_see_link({link:?})"), "seeLink", json!([link]))
    }

    /// Assert that no element matches `link`, visible or not.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_dont_see_link(self, link: &str) -> Self {
        self.expect(format!("assert_dont_see_link({link:?})"), "dontSeeLink", json!([link]))
    }

    /// Assert that the checkbox matching `field` is checked.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_checked(self, field: &str) -> Self {
        self.expect(format!("assert_checked({field:?})"), "checked", json!([field]))
    }

    /// Assert that the checkbox matching `field` isn't checked.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_not_checked(self, field: &str) -> Self {
        self.expect(format!("assert_not_checked({field:?})"), "notChecked", json!([field]))
    }

    /// Assert that the checkbox matching `field` is indeterminate: neither checked nor unchecked.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_indeterminate(self, field: &str) -> Self {
        self.expect(
            format!("assert_indeterminate({field:?})"),
            "indeterminate",
            json!([field]),
        )
    }

    /// Assert that the radio button matching `field` with the value `value` is selected.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_radio_selected(self, field: &str, value: &str) -> Self {
        self.expect(
            format!("assert_radio_selected({field:?}, {value:?})"),
            "radioSelected",
            json!([field, value]),
        )
    }

    /// Assert that no radio button matching `field` is selected.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_radio_not_selected(self, field: &str) -> Self {
        self.expect(
            format!("assert_radio_not_selected({field:?})"),
            "radioNotSelected",
            json!([field]),
        )
    }

    /// Assert that the select box matching `field` has the option with the value `value` selected.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_selected(self, field: &str, value: &str) -> Self {
        self.expect(
            format!("assert_selected({field:?}, {value:?})"),
            "selected",
            json!([field, value]),
        )
    }

    /// Assert that the select box matching `field` doesn't have the option with the value `value`
    /// selected.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_not_selected(self, field: &str, value: &str) -> Self {
        self.expect(
            format!("assert_not_selected({field:?}, {value:?})"),
            "notSelected",
            json!([field, value]),
        )
    }

    /// Assert that the input, text area, or select box matching `field` has the value `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_value(self, field: &str, value: &str) -> Self {
        self.expect(
            format!("assert_value({field:?}, {value:?})"),
            "hasValue",
            json!([field, value]),
        )
    }

    /// Assert that the input, text area, or select box matching `field` doesn't have the value
    /// `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_value_is_not(self, field: &str, value: &str) -> Self {
        self.expect(
            format!("assert_value_is_not({field:?}, {value:?})"),
            "valueIsNot",
            json!([field, value]),
        )
    }

    /// Assert that the element matching `selector` has the attribute `attribute` set to `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_attribute(self, selector: &str, attribute: &str, value: &str) -> Self {
        self.expect(
            format!("assert_attribute({selector:?}, {attribute:?}, {value:?})"),
            "hasAttribute",
            json!([selector, attribute, value]),
        )
    }

    /// Assert that the element matching `selector` doesn't have the attribute `attribute`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_attribute_missing(self, selector: &str, attribute: &str) -> Self {
        self.expect(
            format!("assert_attribute_missing({selector:?}, {attribute:?})"),
            "attributeMissing",
            json!([selector, attribute]),
        )
    }

    /// Assert that the element matching `selector` has the attribute `attribute`, and that it
    /// contains `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_attribute_contains(self, selector: &str, attribute: &str, value: &str) -> Self {
        self.expect(
            format!("assert_attribute_contains({selector:?}, {attribute:?}, {value:?})"),
            "attributeContains",
            json!([selector, attribute, value]),
        )
    }

    /// Assert that the attribute `attribute` of the element matching `selector` doesn't contain
    /// `value`. A missing attribute passes.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_attribute_doesnt_contain(self, selector: &str, attribute: &str, value: &str) -> Self {
        self.expect(
            format!("assert_attribute_doesnt_contain({selector:?}, {attribute:?}, {value:?})"),
            "attributeDoesntContain",
            json!([selector, attribute, value]),
        )
    }

    /// Assert that the element matching `selector` has `aria-{attribute}` set to `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_aria_attribute(self, selector: &str, attribute: &str, value: &str) -> Self {
        self.expect(
            format!("assert_aria_attribute({selector:?}, {attribute:?}, {value:?})"),
            "hasAttribute",
            json!([selector, format!("aria-{attribute}"), value]),
        )
    }

    /// Assert that the element matching `selector` has `data-{attribute}` set to `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_data_attribute(self, selector: &str, attribute: &str, value: &str) -> Self {
        self.expect(
            format!("assert_data_attribute({selector:?}, {attribute:?}, {value:?})"),
            "hasAttribute",
            json!([selector, format!("data-{attribute}"), value]),
        )
    }

    /// Assert that an element matching `selector` is visible.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_visible(self, selector: &str) -> Self {
        self.expect(format!("assert_visible({selector:?})"), "visible", json!([selector]))
    }

    /// Assert that no element matching `selector` is visible. A hidden element, or none at all,
    /// passes.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_missing(self, selector: &str) -> Self {
        self.expect(format!("assert_missing({selector:?})"), "missing", json!([selector]))
    }

    /// Assert that an element matching `selector` is in the page, visible or not.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_present(self, selector: &str) -> Self {
        self.expect(format!("assert_present({selector:?})"), "present", json!([selector]))
    }

    /// Assert that no element matching `selector` is in the page.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_not_present(self, selector: &str) -> Self {
        self.expect(
            format!("assert_not_present({selector:?})"),
            "notPresent",
            json!([selector]),
        )
    }

    /// Assert that the field matching `field` is enabled.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_enabled(self, field: &str) -> Self {
        self.expect(format!("assert_enabled({field:?})"), "enabled", json!([field, false]))
    }

    /// Assert that the field matching `field` is disabled.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_disabled(self, field: &str) -> Self {
        self.expect(format!("assert_disabled({field:?})"), "disabled", json!([field, false]))
    }

    /// Assert that the button matching `button`, such as its label, is enabled.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_button_enabled(self, button: &str) -> Self {
        self.expect(
            format!("assert_button_enabled({button:?})"),
            "enabled",
            json!([button, true]),
        )
    }

    /// Assert that the button matching `button`, such as its label, is disabled.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_button_disabled(self, button: &str) -> Self {
        self.expect(
            format!("assert_button_disabled({button:?})"),
            "disabled",
            json!([button, true]),
        )
    }

    /// Assert that an element matching `selector` has the focus.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_focused(self, selector: &str) -> Self {
        self.expect(format!("assert_focused({selector:?})"), "focused", json!([selector]))
    }

    /// Assert that no element matching `selector` has the focus.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_not_focused(self, selector: &str) -> Self {
        self.expect(
            format!("assert_not_focused({selector:?})"),
            "notFocused",
            json!([selector]),
        )
    }

    /// Assert that no JavaScript error was thrown on the test's pages so far.
    ///
    /// Errors only accumulate, so this assertion doesn't retry.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_no_javascript_errors(self) -> Self {
        self.then(
            "assert_no_javascript_errors()".to_owned(),
            Kind::Console { errors: true },
        )
    }

    /// Assert that the test's pages haven't written to the console so far.
    ///
    /// Messages only accumulate, so this assertion doesn't retry.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_no_console_logs(self) -> Self {
        self.then("assert_no_console_logs()".to_owned(), Kind::Console { errors: false })
    }
}

/// Steps that check the page's URL. Each retries until it passes or 5 seconds pass.
///
/// In the expected scheme, host, port, path, URL, or fragment, `*` matches anything, as in
/// `assert_path_is("/users/*/edit")`.
impl Page {
    /// Assert that the page's URL, without its query string and fragment, is `url`. A `url` that
    /// starts with `/` compares only the path.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_url_is(self, url: &str) -> Self {
        self.expect(format!("assert_url_is({url:?})"), "urlIs", json!([url]))
    }

    /// Assert that the page's URL scheme is `scheme`, such as `http`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_scheme_is(self, scheme: &str) -> Self {
        self.expect(format!("assert_scheme_is({scheme:?})"), "schemeIs", json!([scheme]))
    }

    /// Assert that the page's URL scheme isn't `scheme`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_scheme_is_not(self, scheme: &str) -> Self {
        self.expect(
            format!("assert_scheme_is_not({scheme:?})"),
            "schemeIsNot",
            json!([scheme]),
        )
    }

    /// Assert that the page's host is `host`, such as `127.0.0.1`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_host_is(self, host: &str) -> Self {
        self.expect(format!("assert_host_is({host:?})"), "hostIs", json!([host]))
    }

    /// Assert that the page's host isn't `host`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_host_is_not(self, host: &str) -> Self {
        self.expect(format!("assert_host_is_not({host:?})"), "hostIsNot", json!([host]))
    }

    /// Assert that the page's port is `port`. A URL without a port has its scheme's default port.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_port_is(self, port: &str) -> Self {
        self.expect(format!("assert_port_is({port:?})"), "portIs", json!([port]))
    }

    /// Assert that the page's port isn't `port`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_port_is_not(self, port: &str) -> Self {
        self.expect(format!("assert_port_is_not({port:?})"), "portIsNot", json!([port]))
    }

    /// Assert that the page's path is `path`, such as `/dashboard`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_path_is(self, path: &str) -> Self {
        self.expect(format!("assert_path_is({path:?})"), "pathIs", json!([path]))
    }

    /// Assert that the page's path isn't `path`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_path_is_not(self, path: &str) -> Self {
        self.expect(format!("assert_path_is_not({path:?})"), "pathIsNot", json!([path]))
    }

    /// Assert that the page's path begins with `path`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_path_begins_with(self, path: &str) -> Self {
        self.expect(
            format!("assert_path_begins_with({path:?})"),
            "pathBeginsWith",
            json!([path]),
        )
    }

    /// Assert that the page's path ends with `path`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_path_ends_with(self, path: &str) -> Self {
        self.expect(
            format!("assert_path_ends_with({path:?})"),
            "pathEndsWith",
            json!([path]),
        )
    }

    /// Assert that the page's path contains `path`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_path_contains(self, path: &str) -> Self {
        self.expect(format!("assert_path_contains({path:?})"), "pathContains", json!([path]))
    }

    /// Assert that the page's path is the path of the route that `handler` handles, filled in
    /// with `parameters`.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # mod users { pub async fn show() {} }
    /// # async fn test(page: laravel::testing::Page) {
    /// page.assert_route(users::show, 1).await;
    /// # }
    /// ```
    ///
    /// # Panics
    ///
    /// Panics when the route's URL can't be built, such as when the handler doesn't handle
    /// exactly one route.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_route<H, T>(self, handler: H, parameters: impl RouteParams) -> Self
    where
        H: RouteHandler<T>,
    {
        let routes = self.application.routes();
        let destination = routes
            .destination(
                HandlerId::of(handler),
                parameters.into_params(),
                self.browser.origin.as_str(),
            )
            .unwrap_or_else(|error| panic!("{error}"));
        let path = destination.path.split(['?', '#']).next().unwrap_or("/").to_owned();

        self.expect(format!("assert_route({path:?})"), "pathIs", json!([path]))
    }

    /// Assert that the page's query string has `name` set to `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_query_string_has(self, name: &str, value: &str) -> Self {
        self.expect(
            format!("assert_query_string_has({name:?}, {value:?})"),
            "queryStringHas",
            json!([name, value]),
        )
    }

    /// Assert that the page's query string has `name`, with any value.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_query_string_present(self, name: &str) -> Self {
        self.expect(
            format!("assert_query_string_present({name:?})"),
            "queryStringHas",
            json!([name, null]),
        )
    }

    /// Assert that the page's query string doesn't have `name`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_query_string_missing(self, name: &str) -> Self {
        self.expect(
            format!("assert_query_string_missing({name:?})"),
            "queryStringMissing",
            json!([name]),
        )
    }

    /// Assert that the page's URL fragment, after its `#`, is `fragment`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_fragment_is(self, fragment: &str) -> Self {
        self.expect(
            format!("assert_fragment_is({fragment:?})"),
            "fragmentIs",
            json!([fragment]),
        )
    }

    /// Assert that the page's URL fragment begins with `fragment`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_fragment_begins_with(self, fragment: &str) -> Self {
        self.expect(
            format!("assert_fragment_begins_with({fragment:?})"),
            "fragmentBeginsWith",
            json!([fragment]),
        )
    }

    /// Assert that the page's URL fragment isn't `fragment`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_fragment_is_not(self, fragment: &str) -> Self {
        self.expect(
            format!("assert_fragment_is_not({fragment:?})"),
            "fragmentIsNot",
            json!([fragment]),
        )
    }
}

/// Steps that use the page as a person would.
///
/// Each step waits for its element, such as for a button to be visible and enabled before a
/// click. Steps that type, select, check, or hover retry until they succeed, since repeating them
/// is harmless. Clicks, key presses, drags, `append`, and `type_slowly` run once.
impl Page {
    #[track_caller]
    fn act(self, title: String, target: Target, action: Action, retries: bool) -> Self {
        self.then(
            title,
            Kind::Act {
                target,
                action,
                retries,
            },
        )
    }

    /// Click the element matching `selector`, such as a link's text. Waits for any navigation
    /// the click starts.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn click(self, selector: &str) -> Self {
        let target = Target::new(selector, "enabled");
        self.act(
            format!("click({selector:?})"),
            target,
            Action::Click { right: false },
            false,
        )
    }

    /// Click the element matching `selector` with the right mouse button.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn right_click(self, selector: &str) -> Self {
        let target = Target::new(selector, "enabled");
        self.act(
            format!("right_click({selector:?})"),
            target,
            Action::Click { right: true },
            false,
        )
    }

    /// Press the button matching `button`, such as its label. Among the elements that match, a
    /// button or link wins, so a heading with the same text doesn't get the click.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn press(self, button: &str) -> Self {
        let target = Target {
            press: true,
            ..Target::new(button, "enabled")
        };
        self.act(
            format!("press({button:?})"),
            target,
            Action::Click { right: false },
            false,
        )
    }

    /// Submit the page's form by clicking its first submit button.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn submit(self) -> Self {
        let target = Target::new("[type=\"submit\"]", "enabled");
        self.act("submit()".to_owned(), target, Action::Click { right: false }, false)
    }

    /// Replace the value of the field matching `field` with `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn fill(self, field: &str, value: &str) -> Self {
        let target = Target::new(field, "editable");
        self.act(
            format!("fill({field:?}, {value:?})"),
            target,
            Action::Fill(value.to_owned()),
            true,
        )
    }

    /// Replace the value of the field matching `field` with `value`, as [`fill`](Self::fill) does.
    /// Pest calls this method `type`, which Rust reserves.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn type_text(self, field: &str, value: &str) -> Self {
        let target = Target::new(field, "editable");
        self.act(
            format!("type_text({field:?}, {value:?})"),
            target,
            Action::Fill(value.to_owned()),
            true,
        )
    }

    /// Type `value` into the field matching `field` one key at a time, 100 milliseconds apart,
    /// after what the field already holds. A line break presses Enter and a tab presses Tab, which
    /// moves the focus to the next field.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn type_slowly(self, field: &str, value: &str) -> Self {
        let target = Target::new(field, "editable");
        self.act(
            format!("type_slowly({field:?}, {value:?})"),
            target,
            Action::TypeSlowly(value.to_owned()),
            false,
        )
    }

    /// Add `value` to the end of the value of the field matching `field`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn append(self, field: &str, value: &str) -> Self {
        let target = Target::new(field, "editable");
        self.act(
            format!("append({field:?}, {value:?})"),
            target,
            Action::Append(value.to_owned()),
            false,
        )
    }

    /// Empty the field matching `field`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn clear(self, field: &str) -> Self {
        let target = Target::new(field, "editable");
        self.act(format!("clear({field:?})"), target, Action::Fill(String::new()), true)
    }

    /// Select options in the select box matching `field`, by their values or labels, such as
    /// `"admin"` or, for a multiple select box, `["admin", "editor"]`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn select(self, field: &str, options: impl OneOrMany) -> Self {
        let options = options.into_values();
        let target = Target::new(field, "enabled");
        self.act(
            format!("select({field:?}, {options:?})"),
            target,
            Action::Select(options),
            true,
        )
    }

    /// Check the checkbox matching `field`. To pick one checkbox of a group, use CSS, such as
    /// `input[name="roles[]"][value=admin]`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn check(self, field: &str) -> Self {
        let target = Target::new(field, "enabled");
        self.act(format!("check({field:?})"), target, Action::Check(true), true)
    }

    /// Uncheck the checkbox matching `field`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn uncheck(self, field: &str) -> Self {
        let target = Target::new(field, "enabled");
        self.act(format!("uncheck({field:?})"), target, Action::Check(false), true)
    }

    /// Select the radio button matching `field` whose value is `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn radio(self, field: &str, value: &str) -> Self {
        let target = Target {
            value: Some(value.to_owned()),
            ..Target::new(field, "enabled")
        };
        self.act(
            format!("radio({field:?}, {value:?})"),
            target,
            Action::Click { right: false },
            true,
        )
    }

    /// Choose a file for the file input matching `field`. A relative path resolves against the
    /// application's base path. The input may be hidden, as styled file inputs often are.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn attach(self, field: &str, path: impl Into<PathBuf>) -> Self {
        let path = self.application.config().app.base_path.join(path.into());
        let target = Target::new(field, "attached");
        let title = format!("attach({field:?}, {:?})", path.display().to_string());
        self.act(title, target, Action::Attach(vec![path.display().to_string()]), true)
    }

    /// Focus the element matching `selector` and press each key, such as `"Enter"`, `"a"`, or
    /// `"Control+a"`. Waits for any navigation the keys start.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn keys(self, selector: &str, keys: impl OneOrMany) -> Self {
        let keys = keys.into_values();
        let target = Target::new(selector, "visible");
        self.act(
            format!("keys({selector:?}, {keys:?})"),
            target,
            Action::Keys(keys),
            false,
        )
    }

    /// Move the mouse over the element matching `selector`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn hover(self, selector: &str) -> Self {
        let target = Target::new(selector, "visible");
        self.act(format!("hover({selector:?})"), target, Action::Hover, true)
    }

    /// Drag the element matching `from` onto the element matching `to`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn drag(self, from: &str, to: &str) -> Self {
        let target = Target::new(from, "visible");
        let to_target = Target::new(to, "visible");
        self.act(
            format!("drag({from:?}, {to:?})"),
            target,
            Action::Drag(to_target),
            false,
        )
    }

    /// Open another URL in the page. A path, and a URL on `APP_URL`'s origin, go to the test's
    /// server, as with [`Application::visit`].
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn navigate(self, url: &str) -> Self {
        let url = self.browser.resolve(&self.application, url);
        self.then(format!("navigate({url:?})"), Kind::Browse(Browse::Navigate(url)))
    }

    /// Go back to the previous page in the browser's history.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn back(self) -> Self {
        self.then("back()".to_owned(), Kind::Browse(Browse::Back))
    }

    /// Go forward to the next page in the browser's history.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn forward(self) -> Self {
        self.then("forward()".to_owned(), Kind::Browse(Browse::Forward))
    }

    /// Reload the page.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn refresh(self) -> Self {
        self.then("refresh()".to_owned(), Kind::Browse(Browse::Refresh))
    }

    /// Resize the browser's viewport to `width` by `height` pixels.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn resize(self, width: u32, height: u32) -> Self {
        self.then(
            format!("resize({width}, {height})"),
            Kind::Browse(Browse::Resize(width, height)),
        )
    }
}

/// Methods that read the page. Each runs the page's queued steps first. The getters that read an
/// element wait for it for up to 5 seconds.
impl Page {
    /// The text of the first element matching `selector`, as its `textContent` has it.
    #[track_caller]
    pub fn text(&self, selector: &str) -> impl Future<Output = String> + Send + '_ {
        let read = self.read(
            format!("text({selector:?})"),
            "text",
            json!([selector]),
            Location::caller(),
        );
        async move { read.await.as_str().unwrap_or_default().to_owned() }
    }

    /// The value of the input, text area, or select box matching `selector`.
    #[track_caller]
    pub fn value(&self, selector: &str) -> impl Future<Output = String> + Send + '_ {
        let read = self.read(
            format!("value({selector:?})"),
            "value",
            json!([selector]),
            Location::caller(),
        );
        async move { read.await.as_str().unwrap_or_default().to_owned() }
    }

    /// The attribute `attribute` of the first element matching `selector`, or `None` when the
    /// element doesn't have it.
    #[track_caller]
    pub fn attribute(&self, selector: &str, attribute: &str) -> impl Future<Output = Option<String>> + Send + '_ {
        let title = format!("attribute({selector:?}, {attribute:?})");
        let read = self.read(title, "attribute", json!([selector, attribute]), Location::caller());
        async move { read.await.as_str().map(str::to_owned) }
    }

    /// The page's URL.
    #[track_caller]
    pub fn url(&self) -> impl Future<Output = String> + Send + '_ {
        let read = self.read("url()".to_owned(), "url", json!([]), Location::caller());
        async move { read.await.as_str().unwrap_or_default().to_owned() }
    }

    /// The page's HTML, as the browser serializes it.
    #[track_caller]
    pub fn content(&self) -> impl Future<Output = String> + Send + '_ {
        let read = self.read("content()".to_owned(), "content", json!([]), Location::caller());
        async move { read.await.as_str().unwrap_or_default().to_owned() }
    }

    /// Run JavaScript in the page once and return its value as JSON, such as
    /// `page.script("localStorage.getItem('theme')")`. The script may be an expression, a
    /// function, or a body that starts with `return`. A promise is awaited.
    #[track_caller]
    pub fn script(&self, script: &str) -> impl Future<Output = Value> + Send + '_ {
        let location = Location::caller();
        let title = format!("script({script:?})");
        let source = self::script(script);

        async move {
            self.run_queued().await;
            let deadline = Instant::now() + TIMEOUT;
            match self.browser.session.eval(&source, deadline).await {
                Ok(value) => value,
                Err(failure) => self.fail(&title, location, failure).await,
            }
        }
    }

    async fn read(
        &self,
        title: String,
        operation: &'static str,
        args: Value,
        location: &'static Location<'static>,
    ) -> Value {
        self.run_queued().await;
        let deadline = Instant::now() + TIMEOUT;
        let session = &self.browser.session;
        match retry(deadline, || session.page(operation, args.clone(), deadline)).await {
            Ok(value) => value,
            Err(failure) => self.fail(&title, location, failure).await,
        }
    }
}

thread_local! {
    /// The steps that never ran in the `#[laravel::test]` running on this thread, which the test
    /// reports after it ends, so an error the test returns isn't lost.
    static UNAWAITED: std::cell::RefCell<Option<Vec<String>>> = const { std::cell::RefCell::new(None) };
}

/// Collect the steps that never ran until the guard drops, for [`super::__run_test`].
pub(super) struct Unawaited(());

impl Unawaited {
    pub(super) fn collect() -> Self {
        UNAWAITED.with_borrow_mut(|unawaited| *unawaited = Some(Vec::new()));
        Self(())
    }

    /// The messages for the steps that never ran so far.
    pub(super) fn take(&self) -> Vec<String> {
        UNAWAITED.with_borrow_mut(|unawaited| unawaited.as_mut().map(std::mem::take).unwrap_or_default())
    }
}

impl Drop for Unawaited {
    fn drop(&mut self) {
        UNAWAITED.with_borrow_mut(|unawaited| *unawaited = None);
    }
}

/// Steps that never ran mean the test forgot to await the page, and would pass without checking.
impl Drop for Page {
    fn drop(&mut self) {
        let steps = std::mem::take(&mut *lock(&self.steps));
        let Some(step) = steps.first().filter(|_| !std::thread::panicking()) else {
            return;
        };
        let message = format!(
            "the browser step `{}` never ran: await the page to run its steps, as in `page.assert_see(\"Saved\").await`\n\nat {}",
            step.title, step.location
        );
        let collected = UNAWAITED.with_borrow_mut(|unawaited| match unawaited {
            Some(unawaited) => {
                unawaited.push(message.clone());
                true
            }
            None => false,
        });
        assert!(collected, "{message}");
    }
}

impl IntoFuture for Page {
    type Output = Self;
    type IntoFuture = Pin<Box<dyn Future<Output = Self> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.run_queued().await;
            self
        })
    }
}

impl Page {
    async fn run_queued(&self) {
        let steps = std::mem::take(&mut *lock(&self.steps));
        for step in steps {
            if let Err(failure) = self.run(&step).await {
                self.fail(&step.title, step.location, failure).await;
            }
        }
    }

    async fn run(&self, step: &Step) -> Result<(), Failure> {
        let deadline = Instant::now() + TIMEOUT;
        let session = &self.browser.session;

        match &step.kind {
            Kind::Check { operation, args } => {
                retry(deadline, || session.page(operation, args.clone(), deadline)).await?;
            }
            Kind::Script { script, expected } => {
                retry(deadline, || async {
                    let actual = session.eval(script, deadline).await?;
                    if actual == *expected {
                        Ok(())
                    } else {
                        Err(format!(
                            "expected the script to return `{expected}`, but it returned `{actual}`"
                        ))
                    }
                })
                .await?;
            }
            Kind::Console { errors } => self.check_console(*errors, deadline).await?,
            Kind::Act { action, .. } if let Some(failure) = missing_file(action) => return Err(failure),
            Kind::Act {
                target,
                action,
                retries: true,
            } => {
                retry(deadline, || async {
                    let element = self.locate(target, false, deadline).await?;
                    self.perform(action, &element, deadline).await
                })
                .await?;
            }
            Kind::Act {
                target,
                action,
                retries: false,
            } => {
                let element = retry(deadline, || self.locate(target, false, deadline)).await?;
                self.perform(action, &element, deadline).await?;
                if matches!(action, Action::Click { .. } | Action::Keys(_) | Action::Drag(_)) {
                    self.settle(deadline).await;
                }
            }
            Kind::Browse(browse) => {
                match browse {
                    Browse::Navigate(url) => session.run(&["open", url], deadline).await,
                    Browse::Back => session.run(&["back"], deadline).await,
                    Browse::Forward => session.run(&["forward"], deadline).await,
                    Browse::Refresh => session.run(&["reload"], deadline).await,
                    Browse::Resize(width, height) => {
                        let (width, height) = (width.to_string(), height.to_string());
                        session.run(&["set", "viewport", &width, &height], deadline).await
                    }
                }?;
            }
        }

        Ok(())
    }

    /// Mark the element that `target` finds, and return the CSS selector of the mark.
    async fn locate(&self, target: &Target, keep: bool, deadline: Instant) -> Result<String, Failure> {
        let args = json!([target.selector, target.value, target.need, target.press, keep]);
        let css = self.browser.session.page("locate", args, deadline).await?;

        Ok(css.as_str().unwrap_or_default().to_owned())
    }

    async fn perform(&self, action: &Action, element: &str, deadline: Instant) -> Result<(), Failure> {
        let session = &self.browser.session;

        match action {
            Action::Click { right: false } => session.run(&["click", element], deadline).await.map(drop),
            // `agent-browser click` only presses the left button, so press the right one by hand...
            Action::Click { right: true } => {
                let center = session.page("center", json!([element]), deadline).await?;
                // `mouse move` takes whole pixels...
                let pixel = |value: &Value| format!("{:.0}", value.as_f64().unwrap_or_default().floor());
                let (x, y) = (pixel(&center[0]), pixel(&center[1]));
                session.run(&["mouse", "move", &x, &y], deadline).await?;
                session.run(&["mouse", "down", "right"], deadline).await?;
                session.run(&["mouse", "up", "right"], deadline).await.map(drop)
            }
            Action::Fill(value) => self.fill_value(element, value, deadline).await,
            Action::Append(value) => {
                let current = session.page("value", json!([element]), deadline).await?;
                let value = format!("{}{value}", current.as_str().unwrap_or_default());
                self.fill_value(element, &value, deadline).await
            }
            Action::TypeSlowly(value) => {
                session.page("caretToEnd", json!([element]), deadline).await?;
                for (index, character) in value.chars().enumerate() {
                    if index > 0 {
                        tokio::time::sleep(TYPING_DELAY).await;
                    }
                    let character = match character {
                        '\n' => "Enter".to_owned(),
                        '\t' => "Tab".to_owned(),
                        character => character.to_string(),
                    };
                    let deadline = Instant::now() + TIMEOUT;
                    // `press` sends an ASCII character's key events, but doesn't type other characters...
                    let command: &[&str] = if character.is_ascii() {
                        &["press", &character]
                    } else {
                        &["keyboard", "type", &character]
                    };
                    session.run(command, deadline).await?;
                }
                Ok(())
            }
            Action::Select(options) => {
                let mut args = vec!["select", element];
                args.extend(options.iter().map(String::as_str));
                session.run(&args, deadline).await.map(drop)
            }
            Action::Check(checked) => {
                let command = if *checked { "check" } else { "uncheck" };
                session.run(&[command, element], deadline).await.map(drop)
            }
            Action::Attach(paths) => {
                let mut args = vec!["upload", element];
                args.extend(paths.iter().map(String::as_str));
                session.run(&args, deadline).await.map(drop)
            }
            Action::Hover => session.run(&["hover", element], deadline).await.map(drop),
            Action::Drag(to) => {
                let to = retry(deadline, || self.locate(to, true, deadline)).await?;
                session.run(&["drag", element, &to], deadline).await.map(drop)
            }
            Action::Keys(keys) => {
                session.run(&["focus", element], deadline).await?;
                for key in keys {
                    session.run(&["press", key], deadline).await?;
                }
                Ok(())
            }
        }
    }

    /// Fill a field. A value that starts with `--` would read as one of the driver's options,
    /// so the page's script sets it instead, with the same `input` and `change` events.
    async fn fill_value(&self, element: &str, value: &str, deadline: Instant) -> Result<(), Failure> {
        let session = &self.browser.session;
        if value.starts_with("--") {
            session
                .page("setValue", json!([element, value]), deadline)
                .await
                .map(drop)
        } else {
            session.run(&["fill", element, value], deadline).await.map(drop)
        }
    }

    /// Wait for a navigation that the last action started, if any, to load the next page.
    async fn settle(&self, deadline: Instant) {
        let session = &self.browser.session;
        loop {
            if matches!(
                session.page("navigating", json!([]), deadline).await,
                Ok(Value::Bool(false))
            ) || Instant::now() >= deadline
            {
                return;
            }
            tokio::time::sleep(POLL).await;
        }
    }

    async fn check_console(&self, errors: bool, deadline: Instant) -> Result<(), Failure> {
        let (found, what) = if errors {
            (self.javascript_errors(deadline).await?, "JavaScript errors")
        } else {
            (self.console_messages(false, deadline).await?, "console messages")
        };
        if found.is_empty() {
            return Ok(());
        }

        Err(format!(
            "expected no {what}, but found {}:{}",
            found.len(),
            bullets(&found)
        ))
    }

    async fn javascript_errors(&self, deadline: Instant) -> Result<Vec<String>, Failure> {
        let data = self.browser.session.run(&["errors"], deadline).await?;
        let errors = data["errors"].as_array().cloned().unwrap_or_default();

        Ok(errors
            .iter()
            .map(|error| error["text"].as_str().unwrap_or_default().to_owned())
            .collect())
    }

    async fn console_messages(&self, only_errors: bool, deadline: Instant) -> Result<Vec<String>, Failure> {
        let data = self.browser.session.run(&["console"], deadline).await?;
        let messages = data["messages"].as_array().cloned().unwrap_or_default();

        Ok(messages
            .iter()
            .filter(|message| !only_errors || message["type"] == "error")
            .map(|message| {
                let text = message["text"].as_str().unwrap_or_default();
                format!("[{}] {text}", message["type"].as_str().unwrap_or("log"))
            })
            .collect())
    }

    /// Describe the failed step and the page, then panic. With `BROWSER_DEBUG`, wait for Enter
    /// first, so the developer can look at the browser.
    async fn fail(&self, title: &str, location: &'static Location<'static>, failure: Failure) -> ! {
        let report = self.report(title, &failure).await;

        if server::flag("BROWSER_DEBUG") {
            let mut stderr = std::io::stderr();
            let _ = write!(
                stderr,
                "\n{report}\n\nat {location}\n\nThe browser stays open. Press Enter to continue...\n"
            );
            let _ = stderr.flush();
            // Read on a blocking thread, so the server keeps answering the browser meanwhile...
            let _ = tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new())).await;
        }

        panic!("{report}\n\nat {location}");
    }

    async fn report(&self, title: &str, failure: &str) -> String {
        use std::fmt::Write as _;

        let session = &self.browser.session;
        let deadline = Instant::now() + TIMEOUT;
        let mut report = format!("the browser step `{title}` failed: {failure}\n");

        if let Ok(page) = session
            .eval("({ url: location.href, title: document.title })", deadline)
            .await
        {
            let _ = write!(report, "\nPage: {}", page["url"].as_str().unwrap_or_default());
            if let Some(title) = page["title"].as_str().filter(|title| !title.is_empty()) {
                let _ = write!(report, " ({title})");
            }
        }
        if let Ok(messages) = self.console_messages(true, deadline).await
            && !messages.is_empty()
        {
            let _ = write!(report, "\nConsole errors:{}", bullets(&messages));
        }
        if let Ok(errors) = self.javascript_errors(deadline).await
            && !errors.is_empty()
        {
            let _ = write!(report, "\nJavaScript errors:{}", bullets(&errors));
        }
        let reported: Vec<String> = lock(&self.browser.served.reports.0)
            .iter()
            .map(|error| format!("{error:#}"))
            .collect();
        if !reported.is_empty() {
            let _ = write!(report, "\nErrors the application reported:{}", bullets(&reported));
        }

        let screenshot = screenshot_path();
        let path = screenshot.display().to_string();
        if session.run(&["screenshot", &path], deadline).await.is_ok() {
            let _ = write!(report, "\nScreenshot: {path}");
        }

        if let Ok(snapshot) = session.run(&["snapshot"], deadline).await {
            let snapshot = snapshot["snapshot"].as_str().unwrap_or_default();
            let lines: Vec<&str> = snapshot.lines().collect();
            let _ = write!(
                report,
                "\n\nAccessibility snapshot:\n{}",
                lines
                    .iter()
                    .take(SNAPSHOT_LINES)
                    .copied()
                    .collect::<Vec<_>>()
                    .join("\n")
            );
            if lines.len() > SNAPSHOT_LINES {
                let _ = write!(report, "\n... {} more lines", lines.len() - SNAPSHOT_LINES);
            }
        }

        report
    }
}

/// Why an action can't run however long it retries, such as a file to attach that doesn't exist.
fn missing_file(action: &Action) -> Option<Failure> {
    let Action::Attach(paths) = action else {
        return None;
    };
    let missing = paths.iter().find(|path| !std::path::Path::new(path).is_file())?;

    Some(format!("the file `{missing}` doesn't exist"))
}

fn bullets(items: &[String]) -> String {
    items.iter().fold(String::new(), |mut list, item| {
        list.push_str("\n  - ");
        list.push_str(&item.replace('\n', "\n    "));
        list
    })
}

/// Where a failed test's screenshot goes: a file named after the test, in the temporary directory.
fn screenshot_path() -> PathBuf {
    let directory = std::env::temp_dir().join("laravel-rust-browsers").join("screenshots");
    let _ = std::fs::create_dir_all(&directory);
    let name: String = std::thread::current()
        .name()
        .unwrap_or("browser-test")
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();

    directory.join(format!("{name}.png"))
}
