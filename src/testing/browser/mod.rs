//! Browser tests: open the application in a real browser, use it, and check what it shows.

mod driver;
mod keyboard;
mod server;

use std::ffi::OsStr;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::io::Write as _;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use ::url::Url;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use self::driver::Failure;
use self::server::{Browser, BrowserContext};
use crate::foundation::Application;
use crate::routing::{HandlerId, RouteHandler};
use crate::str::Str as _;
use crate::url::RouteParams;

const TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const TYPING_DELAY: Duration = Duration::from_millis(100);
const SNAPSHOT_LINES: usize = 120;
/// A form's button submits it unless its `type` says otherwise.
const SUBMIT_BUTTONS: &str = "[type=submit], input[type=image], form button:not([type=button], [type=reset]), button[form]:not([type=button], [type=reset])";
const DIRECTORY: &str = ".agent-browser/laravel-rust-browsers";

/// Define steps that each run one of `page.js`'s checks with the method's arguments.
macro_rules! checks {
    ($($(#[$doc:meta])* $name:ident($($argument:ident),*) => $operation:literal;)*) => {
        $(
            $(#[$doc])*
            #[track_caller]
            fn $name(self, $($argument: &str),*) -> Steps<Self::On> {
                expect(self, call(stringify!($name), &[$($argument),*]), $operation, json!([$($argument),*]))
            }
        )*
    };
}

/// Define steps that each compare the page's title or a part of its URL with the method's argument.
macro_rules! comparisons {
    ($($(#[$doc:meta])* $name:ident($expected:ident) => $part:ident $comparison:ident;)*) => {
        $(
            $(#[$doc])*
            #[track_caller]
            fn $name(self, $expected: &str) -> Steps<Self::On> {
                compare(self, call(stringify!($name), &[$expected]), Part::$part, Comparison::$comparison, $expected)
            }
        )*
    };
}

/// Browser tests open the application in a real browser.
///
/// ```no_run
/// use laravel::testing::prelude::*;
///
/// # async fn test(app: Application) {
/// app.visit("/login")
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
    /// The visit is the first step of the page's chain. Awaiting the chain serves the application
    /// on a free port of `127.0.0.1`, starts a browser, opens the page, and runs the steps that
    /// follow. A path, and a URL on `APP_URL`'s origin, go to that server. Other URLs open as they
    /// are.
    ///
    /// Each visit is a new person, with cookies, storage, a session, and tabs of their own. The
    /// pages a test opened earlier stay open, so a test can have several people use the
    /// application at once. To take the same person to another page, use
    /// [`navigate`](InteractsWithBrowser::navigate):
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test<U: laravel::auth::Authenticatable>(app: Application, ada: U, bob: U) {
    /// let ada = app.visit("/chat").acting_as(&ada).await;
    /// let bob = app.visit("/chat").acting_as(&bob).await;
    ///
    /// ada.fill("body", "Hi Bob").press("Send").await;
    /// bob.assert_see("Hi Bob").navigate("/settings").assert_see("Bob's settings").await;
    /// # }
    /// ```
    ///
    /// Every visit's requests reach the test's application, so they see the rows the test
    /// created, the fakes it swapped in, and its clock.
    ///
    /// Browser tests need [`agent-browser`](https://github.com/vercel-labs/agent-browser) and
    /// Chrome headless shell. To install them, check out the
    /// [testing guide](https://github.com/laravel/rust-framework/blob/0.x/docs/testing.md#browser-installation).
    /// Set `BROWSER_HEADED=true` to watch the browser, and `BROWSER_DEBUG=true` to also keep it
    /// open on a failure until you press Enter.
    ///
    /// # Panics
    ///
    /// Awaiting the visit, or the steps that follow it, panics when the application fails to
    /// boot, or when the browser can't start or open the page.
    #[track_caller]
    pub fn visit(&self, url: impl AsRef<str>) -> PendingPage {
        let url = url.as_ref();

        PendingPage {
            application: self.clone(),
            url: url.to_owned(),
            login: None,
            cookies: Vec::new(),
            unrun: Unrun::new(call("visit", &[url]), Location::caller()),
        }
    }
}

/// A page to visit, from [`Application::visit`].
///
/// Its own methods sign in a user or add cookies, for this visit only. The page's steps, from
/// [`InteractsWithBrowser`], chain after them, and one `.await` opens the page, runs the steps, and
/// returns the [`Page`]:
///
/// ```no_run
/// # use laravel::testing::prelude::*;
/// # async fn test(app: Application) {
/// let page = app.visit("/").cookie("theme", "dark").assert_see("Dark mode").await;
/// # }
/// ```
#[must_use = "a visit does nothing unless awaited"]
pub struct PendingPage {
    application: Application,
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
        // The guard's own session format, which `Auth::login` stores...
        let password = user.auth_password().map_or("", |hash| hash.as_str());
        let stored = serde_json::json!({
            "id": user.auth_id(),
            "fingerprint": crate::crypt::hmac::sign(encrypter.key(), [password]),
        });
        self.login = Some(Map::from_iter([("_auth.web".to_owned(), stored)]));
        self
    }

    /// Visit the page with a cookie, which the application reads as `value` even when its
    /// middleware decrypts cookies, as [`TestRequest::cookie`](super::TestRequest::cookie) does.
    pub fn cookie(mut self, name: &str, value: impl AsRef<str>) -> Self {
        self.cookies.push((name.to_owned(), value.as_ref().to_owned()));
        self
    }

    async fn open(mut self) -> Page {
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
            if let Err(failure) = page.context.cookie(name, value).await {
                page.fail(&title, location, failure).await;
            }
        }
        if let Err(failure) = page.context.driver.open(&page.context.resolve(&self.url)).await {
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

/// A page open in a browser, from awaiting [`Application::visit`].
///
/// It keeps the cookies, storage, session, and tabs of its visit, apart from the test's other pages.
///
/// Its steps, such as clicking a button or asserting a text, come from [`InteractsWithBrowser`].
/// They chain, and awaiting the chain runs them in order. Its own methods read the page:
///
/// ```no_run
/// # use laravel::testing::prelude::*;
/// # async fn test(app: Application) {
/// let page = app.visit("/cart").await;
///
/// page.click("Add to cart").assert_see_in("#cart", "1 item").await;
///
/// let total = page.text("#total").await;
/// # }
/// ```
pub struct Page {
    application: Application,
    context: Arc<BrowserContext>,
}

impl fmt::Debug for Page {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Page")
            .field("origin", &self.context.host.origin.as_str())
            .finish_non_exhaustive()
    }
}

/// Steps queued on a page, from the methods of [`InteractsWithBrowser`].
///
/// Awaiting them runs them in order, after the visit when they follow [`Application::visit`], and
/// returns the page.
///
/// # Panics
///
/// Awaiting the steps panics on the first one that fails. The message shows the step, why it
/// failed, the page's URL, its console messages and JavaScript errors, errors the application
/// reported while serving the browser, a screenshot's path, and the page's accessibility tree.
///
/// Dropping a visit or steps that never ran panics too, so a forgotten `.await` fails the test.
#[derive(Debug)]
#[must_use = "steps do nothing unless awaited"]
pub struct Steps<T> {
    // Dropped before `unrun`, so a visit that never ran is the one the panic names...
    on: T,
    steps: Vec<Step>,
    unrun: Unrun,
}

impl<T> Steps<T> {
    fn new(on: T, first: Step) -> Self {
        Self {
            on,
            unrun: Unrun::new(first.title.clone(), first.location),
            steps: vec![first],
        }
    }
}

impl IntoFuture for Steps<PendingPage> {
    type Output = Page;
    type IntoFuture = Pin<Box<dyn Future<Output = Page> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Self { on, steps, mut unrun } = self;
            let page = on.open().await;
            unrun.start();
            page.run_all(steps).await;

            page
        })
    }
}

impl<'a> IntoFuture for Steps<&'a Page> {
    type Output = &'a Page;
    type IntoFuture = Pin<Box<dyn Future<Output = &'a Page> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            let Self { on, steps, mut unrun } = self;
            unrun.start();
            on.run_all(steps).await;

            on
        })
    }
}

#[derive(Debug)]
struct Unrun(Option<(String, &'static Location<'static>)>);

impl Unrun {
    fn new(title: String, location: &'static Location<'static>) -> Self {
        Self(Some((title, location)))
    }

    fn start(&mut self) -> (String, &'static Location<'static>) {
        self.0.take().expect("a visit or a step should start once")
    }
}

impl Drop for Unrun {
    fn drop(&mut self) {
        if let Some((title, location)) = &self.0
            && !std::thread::panicking()
        {
            panic!(
                "the browser step `{title}` never ran: await the page to run its steps, as in `page.assert_see(\"Saved\").await`\n\nat {location}"
            );
        }
    }
}

#[derive(Debug)]
pub struct Step {
    title: String,
    location: &'static Location<'static>,
    kind: Kind,
}

#[derive(Debug)]
enum Kind {
    Check {
        operation: &'static str,
        args: Value,
    },
    Compare {
        part: Part,
        comparison: Comparison,
        expected: String,
    },
    QueryStringHas {
        name: String,
        value: Option<String>,
    },
    QueryStringMissing(String),
    Script {
        script: String,
        expected: Value,
    },
    Execute(String),
    JavascriptErrors,
    ConsoleLogs,
    Act {
        selector: String,
        action: Action,
    },
    Navigate(String),
    Back,
    Forward,
    Refresh,
    Resize(u32, u32),
    DialogOpened(String),
    AnswerDialog(Answer),
    EnterFrame(String),
    LeaveFrame,
    SwitchTab(usize),
    TabCount(usize),
}

#[derive(Clone, Copy, Debug)]
enum Part {
    Title,
    Url,
    Scheme,
    Host,
    Port,
    Path,
    Fragment,
}

impl Part {
    const fn name(self) -> &'static str {
        match self {
            Self::Title => "page title",
            Self::Url => "URL",
            Self::Scheme => "scheme",
            Self::Host => "host",
            Self::Port => "port",
            Self::Path => "path",
            Self::Fragment => "fragment",
        }
    }

    const fn operation(self) -> &'static str {
        match self {
            Self::Title => "title",
            _ => "url",
        }
    }

    fn of(self, read: &Value) -> Result<String, Failure> {
        Ok(match self {
            Self::Title => read.as_str().unwrap_or_default().to_owned(),
            Self::Url => {
                let url = parse_url(read)?;
                let port = url.port().map(|port| format!(":{port}")).unwrap_or_default();
                let host = url.host_str().unwrap_or_default();

                format!("{}://{host}{port}{}", url.scheme(), url.path())
            }
            Self::Scheme => parse_url(read)?.scheme().to_owned(),
            Self::Host => parse_url(read)?.host_str().unwrap_or_default().to_owned(),
            Self::Port => parse_url(read)?.port_or_known_default().unwrap_or(80).to_string(),
            Self::Path => parse_url(read)?.path().to_owned(),
            Self::Fragment => parse_url(read)?.fragment().unwrap_or_default().to_owned(),
        })
    }
}

#[derive(Clone, Copy, Debug)]
enum Comparison {
    Is,
    IsNot,
    Resembles,
    ResemblesUrl,
    BeginsWith,
    EndsWith,
    Contains,
}

impl Comparison {
    fn check(self, subject: &str, actual: &str, expected: &str) -> Result<(), Failure> {
        let (passes, wanted) = match self {
            Self::Is => (actual == expected, "to be"),
            Self::IsNot => (actual != expected, "not to be"),
            Self::Resembles => (actual.resembles(expected), "to be"),
            // The slash that ends a URL may be left out of `expected`, but not added to it...
            Self::ResemblesUrl => (
                actual.resembles(expected) || actual.trim_end_matches('/').resembles(expected),
                "to be",
            ),
            Self::BeginsWith => (actual.starts_with(expected), "to begin with"),
            Self::EndsWith => (actual.ends_with(expected), "to end with"),
            Self::Contains => (actual.contains(expected), "to contain"),
        };
        if passes {
            return Ok(());
        }

        let found = match self {
            Self::IsNot => "it is".to_owned(),
            _ => format!("it's `{actual}`"),
        };

        Err(format!("expected the {subject} {wanted} `{expected}`, but {found}"))
    }
}

#[derive(Debug)]
enum Answer {
    Accept,
    AcceptPrompt(String),
    Dismiss,
}

#[derive(Debug)]
enum Action {
    Click,
    RightClick,
    Press,
    Radio(String),
    Fill(String),
    TypeSlowly(String),
    Append(String),
    Select(Vec<String>),
    Check,
    Uncheck,
    Attach(Vec<String>),
    Hover,
    Drag(String),
    Keys(Vec<String>),
}

impl Action {
    const fn needs(&self) -> &'static str {
        match self {
            Self::Click
            | Self::RightClick
            | Self::Press
            | Self::Radio(_)
            | Self::Select(_)
            | Self::Check
            | Self::Uncheck => "enabled",
            Self::Fill(_) | Self::TypeSlowly(_) | Self::Append(_) => "editable",
            Self::Attach(_) => "attached",
            Self::Hover | Self::Drag(_) | Self::Keys(_) => "visible",
        }
    }

    /// What the selector's match stands for: its button or link, the field it labels, or itself.
    const fn target(&self) -> &'static str {
        match self {
            Self::Press => "button",
            Self::Fill(_) | Self::TypeSlowly(_) | Self::Append(_) | Self::Select(_) | Self::Attach(_) => "field",
            _ => "element",
        }
    }

    /// Whether repeating the action is harmless, so it retries together with its element's lookup.
    const fn is_repeatable(&self) -> bool {
        matches!(
            self,
            Self::Radio(_)
                | Self::Fill(_)
                | Self::Select(_)
                | Self::Check
                | Self::Uncheck
                | Self::Attach(_)
                | Self::Hover
        )
    }

    const fn may_navigate(&self) -> bool {
        matches!(
            self,
            Self::Click | Self::RightClick | Self::Press | Self::Keys(_) | Self::Drag(_)
        )
    }
}

async fn retry<T, F, Fut>(deadline: Instant, mut attempt: F) -> Result<T, Failure>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, Failure>>,
{
    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(failure) => {
                if let Some(blocked) = driver::blocked_by_dialog(&failure) {
                    return Err(blocked);
                }
                if Instant::now() >= deadline {
                    return Err(failure);
                }

                tokio::time::sleep(POLL_INTERVAL).await;
            }
        }
    }
}

fn call(name: &str, arguments: &[&str]) -> String {
    let arguments: Vec<String> = arguments.iter().map(|argument| format!("{argument:?}")).collect();

    format!("{name}({})", arguments.join(", "))
}

/// What [`InteractsWithBrowser`] needs to queue a step.
///
/// The `laravel` crate doesn't export this trait, so applications can't call these methods.
pub trait StepsInternals: Sized {
    type On: StepsInternals<On = Self::On>;

    fn application(&self) -> &Application;

    fn push(self, step: Step) -> Steps<Self::On>;
}

impl StepsInternals for PendingPage {
    type On = Self;

    fn application(&self) -> &Application {
        &self.application
    }

    fn push(self, step: Step) -> Steps<Self> {
        Steps::new(self, step)
    }
}

impl<'a> StepsInternals for &'a Page {
    type On = &'a Page;

    fn application(&self) -> &Application {
        &self.application
    }

    fn push(self, step: Step) -> Steps<&'a Page> {
        Steps::new(self, step)
    }
}

impl<T: StepsInternals<On = T>> StepsInternals for Steps<T> {
    type On = T;

    fn application(&self) -> &Application {
        self.on.application()
    }

    fn push(mut self, step: Step) -> Self {
        self.steps.push(step);
        self
    }
}

#[track_caller]
fn then<P: StepsInternals>(page: P, title: String, kind: Kind) -> Steps<P::On> {
    page.push(Step {
        title,
        location: Location::caller(),
        kind,
    })
}

#[track_caller]
fn expect<P: StepsInternals>(page: P, title: String, operation: &'static str, args: Value) -> Steps<P::On> {
    then(page, title, Kind::Check { operation, args })
}

#[track_caller]
fn compare<P: StepsInternals>(
    page: P,
    title: String,
    part: Part,
    comparison: Comparison,
    expected: &str,
) -> Steps<P::On> {
    then(
        page,
        title,
        Kind::Compare {
            part,
            comparison,
            expected: expected.to_owned(),
        },
    )
}

#[track_caller]
fn act<P: StepsInternals>(page: P, title: String, selector: &str, action: Action) -> Steps<P::On> {
    then(
        page,
        title,
        Kind::Act {
            selector: selector.to_owned(),
            action,
        },
    )
}

/// The steps of a browser test, such as clicking a button or asserting a text.
///
/// They queue on a [`Page`], or on the visit that [`Application::visit`] returns, and chain.
/// Awaiting the chain runs its steps in order and returns the page:
///
/// ```no_run
/// use laravel::testing::prelude::*;
///
/// # async fn test(app: Application) {
/// let page = app.visit("/cart").assert_see("Your cart").await;
///
/// page.click("Checkout").assert_path_is("/checkout").await;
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
///   ones whose visible text is exactly the string, such as a button's label. For steps and
///   assertions that use a field, the text of a `<label>` stands for its field, except for a radio
///   button found by its value. Attribute assertions check the `<label>` itself.
///
/// When several elements match, a step uses the first one it can, such as the first visible and
/// enabled one for a click. [`press`](Self::press) prefers buttons and links.
///
/// # Waiting
///
/// Assertions, and the lookup of the element a step uses, retry for up to 5 seconds, so a step
/// waits for content that a script or a slow response adds. The assertions on console messages and
/// JavaScript errors don't retry, since those only accumulate.
///
/// Steps that fill, select, check, or hover retry until they succeed, since repeating them is
/// harmless. Clicks, key presses, drags, [`append`](Self::append),
/// [`type_in_slowly`](Self::type_in_slowly), and [`navigate`](Self::navigate) run once, so a slow
/// page can't make them run twice. When a re-render replaces a step's element before the step uses
/// it, the step finds the new one.
///
/// After a click, the page waits for any navigation the click started. [`back`](Self::back) and
/// [`forward`](Self::forward) wait for the page they go to.
///
/// # URLs
///
/// In the URL, scheme, host, path, or fragment that an `_is` assertion expects, `*` matches
/// anything, as in `assert_path_is("/users/*/edit")`. The `_is_not` assertions compare exactly.
///
/// # Dialogs
///
/// A JavaScript `confirm` or `prompt` dialog blocks the page until a step answers it. `alert`
/// dialogs close by themselves.
///
/// # Tabs and frames
///
/// A click that opens a tab or window goes on in it. [`switch_to_tab`](Self::switch_to_tab) goes
/// back to another one, and [`within_frame`](Self::within_frame) runs steps inside an iframe.
///
/// # Panics
///
/// Awaiting the steps panics on the first one that fails, as [`Steps`] describes.
pub trait InteractsWithBrowser: StepsInternals {
    comparisons! {
        /// Assert that the page's title is `title`.
        assert_title(title) => Title Is;
        /// Assert that the page's title contains `text`.
        assert_title_contains(text) => Title Contains;
    }

    checks! {
        /// Assert that the page shows `text` in a visible element. The text matches without regard
        /// to letter case or extra whitespace.
        assert_see(text) => "see";
        /// Assert that no visible element shows `text`.
        assert_dont_see(text) => "dontSee";
        /// Assert that an element matching `selector` shows `text`.
        assert_see_in(selector, text) => "seeIn";
        /// Assert that no element matching `selector` contains `text`, visible or not.
        assert_dont_see_in(selector, text) => "dontSeeIn";
        /// Assert that the element matching `selector` contains some text.
        assert_see_anything_in(selector) => "seeAnythingIn";
        /// Assert that the element matching `selector` contains no text.
        assert_see_nothing_in(selector) => "seeNothingIn";
    }

    /// Assert that exactly `count` elements match `selector`.
    #[track_caller]
    fn assert_count(self, selector: &str, count: usize) -> Steps<Self::On> {
        expect(
            self,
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
    fn assert_script(self, expression: &str, expected: impl Serialize) -> Steps<Self::On> {
        let expected = serde_json::to_value(expected).expect("the expected value should serialize");
        then(
            self,
            format!("assert_script({expression:?}, {expected})"),
            Kind::Script {
                script: expression.to_owned(),
                expected,
            },
        )
    }

    checks! {
        /// Assert that the page's HTML contains `code`, as the browser serializes it.
        assert_source_has(code) => "sourceHas";
        /// Assert that the page's HTML doesn't contain `code`.
        assert_source_missing(code) => "sourceMissing";
        /// Assert that the HTML inside the element matching `selector` contains `code`.
        assert_source_in_has(selector, code) => "sourceInHas";
        /// Assert that the HTML inside the element matching `selector` doesn't contain `code`.
        assert_source_in_missing(selector, code) => "sourceInMissing";
        /// Assert that a visible link has the text `link`, or matches `link` as CSS or `@name`.
        /// Other elements with that text don't count.
        assert_see_link(link) => "seeLink";
        /// Assert that no link has the text `link`, or matches `link` as CSS or `@name`, visible
        /// or not.
        assert_dont_see_link(link) => "dontSeeLink";
        /// Assert that the checkbox matching `field`, such as by its label's text, is checked.
        assert_checked(field) => "checked";
        /// Assert that the checkbox matching `field`, such as by its label's text, isn't checked.
        assert_not_checked(field) => "notChecked";
        /// Assert that the checkbox matching `field` is indeterminate: neither checked nor
        /// unchecked.
        assert_indeterminate(field) => "indeterminate";
        /// Assert that the radio button matching `field` with the value `value` is selected.
        assert_radio_selected(field, value) => "radioSelected";
        /// Assert that no radio button matching `field` is selected.
        assert_radio_not_selected(field) => "radioNotSelected";
        /// Assert that the select box matching `field` has the option with the value `value`
        /// selected.
        assert_selected(field, value) => "selected";
        /// Assert that the select box matching `field` doesn't have the option with the value
        /// `value` selected.
        assert_not_selected(field, value) => "notSelected";
        /// Assert that the input, text area, or select box matching `field` has the value `value`.
        assert_value(field, value) => "hasValue";
        /// Assert that the input, text area, or select box matching `field` doesn't have the value
        /// `value`.
        assert_value_is_not(field, value) => "valueIsNot";
        /// Assert that the element matching `selector` has the attribute `attribute` set to
        /// `value`.
        assert_attribute(selector, attribute, value) => "hasAttribute";
        /// Assert that the element matching `selector` doesn't have the attribute `attribute`.
        assert_attribute_missing(selector, attribute) => "attributeMissing";
        /// Assert that the element matching `selector` has the attribute `attribute`, and that it
        /// contains `value`.
        assert_attribute_contains(selector, attribute, value) => "attributeContains";
        /// Assert that the attribute `attribute` of the element matching `selector` doesn't contain
        /// `value`. A missing attribute passes.
        assert_attribute_doesnt_contain(selector, attribute, value) => "attributeDoesntContain";
    }

    /// Assert that the element matching `selector` has `aria-{attribute}` set to `value`.
    #[track_caller]
    fn assert_aria_attribute(self, selector: &str, attribute: &str, value: &str) -> Steps<Self::On> {
        expect(
            self,
            format!("assert_aria_attribute({selector:?}, {attribute:?}, {value:?})"),
            "hasAttribute",
            json!([selector, format!("aria-{attribute}"), value]),
        )
    }

    /// Assert that the element matching `selector` has `data-{attribute}` set to `value`.
    #[track_caller]
    fn assert_data_attribute(self, selector: &str, attribute: &str, value: &str) -> Steps<Self::On> {
        expect(
            self,
            format!("assert_data_attribute({selector:?}, {attribute:?}, {value:?})"),
            "hasAttribute",
            json!([selector, format!("data-{attribute}"), value]),
        )
    }

    checks! {
        /// Assert that an element matching `selector` is visible.
        assert_visible(selector) => "visible";
        /// Assert that no element matching `selector` is visible. A hidden element, or none at all,
        /// passes.
        assert_missing(selector) => "missing";
        /// Assert that an element matching `selector` is in the page, visible or not.
        assert_present(selector) => "present";
        /// Assert that no element matching `selector` is in the page.
        assert_not_present(selector) => "notPresent";
        /// Assert that the field matching `field` is enabled.
        assert_enabled(field) => "enabled";
        /// Assert that the field matching `field` is disabled.
        assert_disabled(field) => "disabled";
        /// Assert that the button matching `button`, such as its label, is enabled.
        assert_button_enabled(button) => "buttonEnabled";
        /// Assert that the button matching `button`, such as its label, is disabled.
        assert_button_disabled(button) => "buttonDisabled";
        /// Assert that an element matching `selector` has the focus.
        assert_focused(selector) => "focused";
        /// Assert that no element matching `selector` has the focus.
        assert_not_focused(selector) => "notFocused";
    }

    /// Assert that no JavaScript error was thrown on the visit's pages so far.
    ///
    /// Errors only accumulate, so this assertion doesn't retry.
    #[track_caller]
    fn assert_no_javascript_errors(self) -> Steps<Self::On> {
        then(self, "assert_no_javascript_errors()".to_owned(), Kind::JavascriptErrors)
    }

    /// Assert that the visit's pages haven't written to the console so far.
    ///
    /// Messages only accumulate, so this assertion doesn't retry.
    #[track_caller]
    fn assert_no_console_logs(self) -> Steps<Self::On> {
        then(self, "assert_no_console_logs()".to_owned(), Kind::ConsoleLogs)
    }

    /// Assert that a JavaScript `confirm` or `prompt` dialog that says `message` is open. Waits
    /// for it, as the other assertions do.
    #[track_caller]
    fn assert_dialog_opened(self, message: &str) -> Steps<Self::On> {
        then(
            self,
            call("assert_dialog_opened", &[message]),
            Kind::DialogOpened(message.to_owned()),
        )
    }

    /// Close the open dialog with its OK button. A prompt returns the text it started with.
    #[track_caller]
    fn accept_dialog(self) -> Steps<Self::On> {
        then(self, "accept_dialog()".to_owned(), Kind::AnswerDialog(Answer::Accept))
    }

    /// Type `text` into the open prompt and close it with its OK button, so the prompt returns
    /// `text`. Fails when the open dialog is a `confirm`, which has nowhere to type.
    #[track_caller]
    fn accept_prompt(self, text: impl AsRef<str>) -> Steps<Self::On> {
        let text = text.as_ref();

        then(
            self,
            call("accept_prompt", &[text]),
            Kind::AnswerDialog(Answer::AcceptPrompt(text.to_owned())),
        )
    }

    /// Close the open dialog with its Cancel button.
    #[track_caller]
    fn dismiss_dialog(self) -> Steps<Self::On> {
        then(self, "dismiss_dialog()".to_owned(), Kind::AnswerDialog(Answer::Dismiss))
    }

    /// Go on in the visit's tab at `index`, counting from 0 in the order the tabs opened. Waits
    /// for a tab that opens later.
    #[track_caller]
    fn switch_to_tab(self, index: usize) -> Steps<Self::On> {
        then(self, format!("switch_to_tab({index})"), Kind::SwitchTab(index))
    }

    /// Assert that the visit has `count` tabs and windows open.
    #[track_caller]
    fn assert_tab_count(self, count: usize) -> Steps<Self::On> {
        then(self, format!("assert_tab_count({count})"), Kind::TabCount(count))
    }

    /// Run `steps` inside the iframe matching `selector`, once its page has loaded. They find
    /// elements and check text in the frame's page, and their scripts run in it. The frame's page
    /// must have the test's own origin, and can't be a frame inside another frame.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(app: Application) {
    /// app.visit("/checkout")
    ///     .within_frame("#payment", |frame| frame.fill("card", "4242 4242 4242 4242").press("Pay"))
    ///     .assert_see("Paid")
    ///     .await;
    /// # }
    /// ```
    #[track_caller]
    fn within_frame(self, selector: &str, steps: impl FnOnce(Steps<Self::On>) -> Steps<Self::On>) -> Steps<Self::On> {
        let title = call("within_frame", &[selector]);
        let inside = steps(then(self, title.clone(), Kind::EnterFrame(selector.to_owned())));

        then(inside, format!("the end of {title}"), Kind::LeaveFrame)
    }

    /// Assert that the page's URL, without its query string and fragment, is `url`. A `url`
    /// that starts with `/` compares only the path.
    #[track_caller]
    fn assert_url_is(self, url: &str) -> Steps<Self::On> {
        let (part, comparison) = if url.starts_with('/') {
            (Part::Path, Comparison::Resembles)
        } else {
            (Part::Url, Comparison::ResemblesUrl)
        };

        compare(self, call("assert_url_is", &[url]), part, comparison, url)
    }

    comparisons! {
        /// Assert that the page's URL scheme is `scheme`, such as `http`.
        assert_scheme_is(scheme) => Scheme Resembles;
        /// Assert that the page's URL scheme isn't `scheme`.
        assert_scheme_is_not(scheme) => Scheme IsNot;
        /// Assert that the page's host is `host`, such as `127.0.0.1`.
        assert_host_is(host) => Host Resembles;
        /// Assert that the page's host isn't `host`.
        assert_host_is_not(host) => Host IsNot;
    }

    /// Assert that the page's port is `port`. A URL without a port has its scheme's default
    /// port.
    #[track_caller]
    fn assert_port_is(self, port: u16) -> Steps<Self::On> {
        compare(
            self,
            format!("assert_port_is({port})"),
            Part::Port,
            Comparison::Is,
            &port.to_string(),
        )
    }

    /// Assert that the page's port isn't `port`.
    #[track_caller]
    fn assert_port_is_not(self, port: u16) -> Steps<Self::On> {
        compare(
            self,
            format!("assert_port_is_not({port})"),
            Part::Port,
            Comparison::IsNot,
            &port.to_string(),
        )
    }

    comparisons! {
        /// Assert that the page's path is `path`, such as `/dashboard`.
        assert_path_is(path) => Path Resembles;
        /// Assert that the page's path isn't `path`.
        assert_path_is_not(path) => Path IsNot;
        /// Assert that the page's path begins with `path`.
        assert_path_begins_with(path) => Path BeginsWith;
        /// Assert that the page's path ends with `path`.
        assert_path_ends_with(path) => Path EndsWith;
        /// Assert that the page's path contains `path`.
        assert_path_contains(path) => Path Contains;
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
    fn assert_route<H, T>(self, handler: H, parameters: impl RouteParams) -> Steps<Self::On>
    where
        H: RouteHandler<T>,
    {
        let routes = self.application().routes();
        let destination = routes
            .destination(HandlerId::of(handler), parameters.into_params(), "http://127.0.0.1")
            .unwrap_or_else(|error| panic!("{error}"));
        let path = destination.path.split(['?', '#']).next().unwrap_or("/").to_owned();

        compare(
            self,
            format!("assert_route({path:?})"),
            Part::Path,
            Comparison::Resembles,
            &path,
        )
    }

    /// Assert that the page's query string has `name` set to `value`.
    #[track_caller]
    fn assert_query_string_has(self, name: &str, value: &str) -> Steps<Self::On> {
        then(
            self,
            call("assert_query_string_has", &[name, value]),
            Kind::QueryStringHas {
                name: name.to_owned(),
                value: Some(value.to_owned()),
            },
        )
    }

    /// Assert that the page's query string has `name`, with any value.
    #[track_caller]
    fn assert_query_string_present(self, name: &str) -> Steps<Self::On> {
        then(
            self,
            call("assert_query_string_present", &[name]),
            Kind::QueryStringHas {
                name: name.to_owned(),
                value: None,
            },
        )
    }

    /// Assert that the page's query string doesn't have `name`.
    #[track_caller]
    fn assert_query_string_missing(self, name: &str) -> Steps<Self::On> {
        then(
            self,
            call("assert_query_string_missing", &[name]),
            Kind::QueryStringMissing(name.to_owned()),
        )
    }

    comparisons! {
        /// Assert that the page's URL fragment, after its `#`, is `fragment`.
        assert_fragment_is(fragment) => Fragment Resembles;
        /// Assert that the page's URL fragment begins with `fragment`.
        assert_fragment_begins_with(fragment) => Fragment BeginsWith;
        /// Assert that the page's URL fragment isn't `fragment`.
        assert_fragment_is_not(fragment) => Fragment IsNot;
    }

    /// Click the element matching `selector`, such as a link's text, first scrolling it into
    /// view inside any container that scrolls it. Waits for any navigation the click starts.
    #[track_caller]
    fn click(self, selector: &str) -> Steps<Self::On> {
        act(self, call("click", &[selector]), selector, Action::Click)
    }

    /// Click the element matching `selector` with the right mouse button.
    #[track_caller]
    fn right_click(self, selector: &str) -> Steps<Self::On> {
        act(self, call("right_click", &[selector]), selector, Action::RightClick)
    }

    /// Press the button matching `button`, such as its label. Among the elements that match, a
    /// button or link wins, so a heading with the same text doesn't get the click.
    #[track_caller]
    fn press(self, button: &str) -> Steps<Self::On> {
        act(self, call("press", &[button]), button, Action::Press)
    }

    /// Submit the page's form by clicking its first submit button.
    #[track_caller]
    fn submit(self) -> Steps<Self::On> {
        act(self, "submit()".to_owned(), SUBMIT_BUTTONS, Action::Click)
    }

    /// Replace the value of the field matching `field` with `value`. Date, time, color, and range
    /// inputs, which can't be typed into, get the value as a person picking it would give it. Fails
    /// when one of them, or a number input, can't hold `value`.
    #[track_caller]
    fn fill(self, field: &str, value: impl AsRef<str>) -> Steps<Self::On> {
        let value = value.as_ref();

        act(
            self,
            call("fill", &[field, value]),
            field,
            Action::Fill(value.to_owned()),
        )
    }

    /// Replace the value of the field matching `field` with `value`, as [`fill`](Self::fill) does.
    #[track_caller]
    fn type_in(self, field: &str, value: impl AsRef<str>) -> Steps<Self::On> {
        let value = value.as_ref();

        act(
            self,
            call("type_in", &[field, value]),
            field,
            Action::Fill(value.to_owned()),
        )
    }

    /// Type `value` into the field matching `field` one key at a time, 100 milliseconds apart,
    /// after what the field already holds. A line break presses Enter and a tab presses Tab, which
    /// moves the focus to the next field.
    #[track_caller]
    fn type_in_slowly(self, field: &str, value: impl AsRef<str>) -> Steps<Self::On> {
        let value = value.as_ref();

        act(
            self,
            call("type_in_slowly", &[field, value]),
            field,
            Action::TypeSlowly(value.to_owned()),
        )
    }

    /// Add `value` to the end of the value of the field matching `field`.
    #[track_caller]
    fn append(self, field: &str, value: impl AsRef<str>) -> Steps<Self::On> {
        let value = value.as_ref();

        act(
            self,
            call("append", &[field, value]),
            field,
            Action::Append(value.to_owned()),
        )
    }

    /// Empty the field matching `field`.
    #[track_caller]
    fn clear(self, field: &str) -> Steps<Self::On> {
        act(self, call("clear", &[field]), field, Action::Fill(String::new()))
    }

    /// Select options in the select box matching `field`, by their values or labels, such as
    /// `"admin"` or, for a multiple select box, `["admin", "editor"]`.
    #[track_caller]
    fn select(self, field: &str, options: impl IntoValues) -> Steps<Self::On> {
        let options = options.into_values();

        act(
            self,
            format!("select({field:?}, {options:?})"),
            field,
            Action::Select(options),
        )
    }

    /// Check the checkbox matching `field`. To pick one checkbox of a group, use CSS, such as
    /// `input[name="roles[]"][value=admin]`.
    #[track_caller]
    fn check(self, field: &str) -> Steps<Self::On> {
        act(self, call("check", &[field]), field, Action::Check)
    }

    /// Uncheck the checkbox matching `field`.
    #[track_caller]
    fn uncheck(self, field: &str) -> Steps<Self::On> {
        act(self, call("uncheck", &[field]), field, Action::Uncheck)
    }

    /// Select the radio button matching `field` whose value is `value`.
    #[track_caller]
    fn radio(self, field: &str, value: &str) -> Steps<Self::On> {
        act(
            self,
            call("radio", &[field, value]),
            field,
            Action::Radio(value.to_owned()),
        )
    }

    /// Choose files for the file input matching `field`, as one path or, for an input that
    /// accepts several, as `<input type="file" multiple>` does, a list such as
    /// `["one.jpg", "two.jpg"]`. A relative path resolves against the application's base path.
    /// The input may be hidden, as styled file inputs often are.
    #[track_caller]
    fn attach(self, field: &str, paths: impl IntoValues) -> Steps<Self::On> {
        let base = &self.application().config().app.base_path;
        let paths: Vec<String> = paths
            .into_values()
            .into_iter()
            .map(|path| base.join(path).display().to_string())
            .collect();

        act(
            self,
            format!("attach({field:?}, {paths:?})"),
            field,
            Action::Attach(paths),
        )
    }

    /// Focus the element matching `selector` and press each key, such as `"Enter"`, `"a"`, or
    /// `"Control+a"`. Waits for any navigation the keys start.
    #[track_caller]
    fn keys(self, selector: &str, keys: impl IntoValues) -> Steps<Self::On> {
        let keys = keys.into_values();

        act(
            self,
            format!("keys({selector:?}, {keys:?})"),
            selector,
            Action::Keys(keys),
        )
    }

    /// Move the mouse over the element matching `selector`.
    #[track_caller]
    fn hover(self, selector: &str) -> Steps<Self::On> {
        act(self, call("hover", &[selector]), selector, Action::Hover)
    }

    /// Drag the element matching `from` onto the element matching `to`.
    #[track_caller]
    fn drag(self, from: &str, to: &str) -> Steps<Self::On> {
        act(self, call("drag", &[from, to]), from, Action::Drag(to.to_owned()))
    }

    /// Run JavaScript in the page once, for what it does, and ignore its value. The script may be
    /// an expression, a function, or a body that starts with `return`. A promise is awaited. To
    /// read the script's value, use [`Page::script`].
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(page: laravel::testing::Page) {
    /// page.execute("window.scrollTo(0, 0)").click("Load more").await;
    /// # }
    /// ```
    #[track_caller]
    fn execute(self, script: &str) -> Steps<Self::On> {
        then(self, call("execute", &[script]), Kind::Execute(script.to_owned()))
    }

    /// Open another URL in the page. A path, and a URL on `APP_URL`'s origin, go to the test's
    /// server, as with [`Application::visit`].
    #[track_caller]
    fn navigate(self, url: impl AsRef<str>) -> Steps<Self::On> {
        let url = url.as_ref();

        then(self, call("navigate", &[url]), Kind::Navigate(url.to_owned()))
    }

    /// Go back to the previous page in the browser's history. Waits for the page it goes to.
    #[track_caller]
    fn back(self) -> Steps<Self::On> {
        then(self, "back()".to_owned(), Kind::Back)
    }

    /// Go forward to the next page in the browser's history. Waits for the page it goes to.
    #[track_caller]
    fn forward(self) -> Steps<Self::On> {
        then(self, "forward()".to_owned(), Kind::Forward)
    }

    /// Reload the page.
    #[track_caller]
    fn refresh(self) -> Steps<Self::On> {
        then(self, "refresh()".to_owned(), Kind::Refresh)
    }

    /// Resize the browser's viewport to `width` by `height` pixels.
    #[track_caller]
    fn resize(self, width: u32, height: u32) -> Steps<Self::On> {
        then(self, format!("resize({width}, {height})"), Kind::Resize(width, height))
    }
}

impl<T: StepsInternals> InteractsWithBrowser for T {}

/// Methods that read the page.
///
/// Each panics as a failed step does when it can't read the page. The ones that read an element
/// wait up to 5 seconds for it.
impl Page {
    /// The text of the first element matching `selector`, as its `textContent` has it.
    #[track_caller]
    pub fn text(&self, selector: &str) -> impl Future<Output = String> + Send + '_ {
        self.read_string(format!("text({selector:?})"), "text", json!([selector]))
    }

    /// The value of the input, text area, or select box matching `selector`.
    #[track_caller]
    pub fn value(&self, selector: &str) -> impl Future<Output = String> + Send + '_ {
        self.read_string(format!("value({selector:?})"), "value", json!([selector]))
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
        self.read_string("url()".to_owned(), "url", json!([]))
    }

    /// The page's HTML, as the browser serializes it.
    #[track_caller]
    pub fn content(&self) -> impl Future<Output = String> + Send + '_ {
        self.read_string("content()".to_owned(), "content", json!([]))
    }

    /// Run JavaScript in the page once and return its value as a `T`, which is read from the
    /// value's JSON. The script may be an expression, a function, a body that starts with `return`,
    /// or several statements, which return the value of the last one. A promise is awaited.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(page: laravel::testing::Page) {
    /// let theme: String = page.script("localStorage.getItem('theme')").await;
    /// let items: Vec<String> = page.script("window.cart.items.map((item) => item.name)").await;
    /// # }
    /// ```
    ///
    /// To run a script only for what it does, use [`execute`](InteractsWithBrowser::execute).
    #[track_caller]
    pub fn script<T: DeserializeOwned>(&self, script: &str) -> impl Future<Output = T> + Send + '_ {
        let location = Location::caller();
        let title = format!("script({script:?})");
        let source = script.to_owned();

        async move {
            let failure = match self.context.driver.script(&source).await {
                Ok(value) => match T::deserialize(&value) {
                    Ok(value) => return value,
                    Err(error) => format!(
                        "expected the script to return a `{}`, but it returned `{value}`: {error}",
                        std::any::type_name::<T>()
                    ),
                },
                Err(failure) => failure,
            };

            self.fail(&title, location, failure).await
        }
    }

    #[track_caller]
    fn read_string(
        &self,
        title: String,
        operation: &'static str,
        args: Value,
    ) -> impl Future<Output = String> + Send + '_ {
        let read = self.read(title, operation, args, Location::caller());

        async move { read.await.as_str().unwrap_or_default().to_owned() }
    }

    async fn read(
        &self,
        title: String,
        operation: &'static str,
        args: Value,
        location: &'static Location<'static>,
    ) -> Value {
        let deadline = Instant::now() + TIMEOUT;
        let driver = &self.context.driver;
        match retry(deadline, || driver.page(operation, &args)).await {
            Ok(value) => value,
            Err(failure) => self.fail(&title, location, failure).await,
        }
    }
}

impl Page {
    async fn run_all(&self, steps: Vec<Step>) {
        for step in steps {
            if let Err(failure) = self.run(&step).await {
                self.fail(&step.title, step.location, failure).await;
            }
        }
    }

    async fn run(&self, step: &Step) -> Result<(), Failure> {
        let deadline = Instant::now() + TIMEOUT;
        let driver = &self.context.driver;

        match &step.kind {
            Kind::Check { operation, args } => retry(deadline, || driver.page(operation, args)).await.map(drop),
            Kind::Compare {
                part,
                comparison,
                expected,
            } => {
                retry(deadline, || async {
                    let actual = part.of(&driver.page(part.operation(), &json!([])).await?)?;

                    comparison.check(part.name(), &actual, expected)
                })
                .await
            }
            Kind::QueryStringHas { name, value } => {
                retry(deadline, || async {
                    query_string_has(
                        &parse_url(&driver.page("url", &json!([])).await?)?,
                        name,
                        value.as_deref(),
                    )
                })
                .await
            }
            Kind::QueryStringMissing(name) => {
                retry(deadline, || async {
                    query_string_missing(&parse_url(&driver.page("url", &json!([])).await?)?, name)
                })
                .await
            }
            Kind::Script { script, expected } => {
                retry(deadline, || async {
                    let actual = driver.script(script).await?;
                    if actual == *expected {
                        Ok(())
                    } else {
                        Err(format!(
                            "expected the script to return `{expected}`, but it returned `{actual}`"
                        ))
                    }
                })
                .await
            }
            Kind::Execute(script) => driver.script(script).await.map(drop),
            Kind::JavascriptErrors => expect_none("JavaScript errors", &driver.javascript_errors().await?),
            Kind::ConsoleLogs => expect_none("console messages", &driver.console_messages().await?),
            Kind::Act { selector, action } => {
                if let Action::Attach(paths) = action
                    && let Some(path) = paths.iter().find(|path| !Path::new(path).is_file())
                {
                    return Err(format!("the file `{path}` doesn't exist"));
                }

                if let Action::Keys(keys) = action {
                    keys.iter().try_for_each(|key| keyboard::chord(key).map(drop))?;
                }

                if action.is_repeatable() {
                    retry(deadline, || async {
                        let element = self.locate(selector, action).await?;
                        self.perform(action, &element, deadline).await
                    })
                    .await?;
                } else {
                    loop {
                        let element = retry(deadline, || self.locate(selector, action)).await?;
                        match self.perform(action, &element, deadline).await {
                            Err(failure) if is_gone(&failure, &element) && Instant::now() < deadline => {}
                            Err(failure) if is_missed(&failure) && Instant::now() < deadline => {
                                tokio::time::sleep(POLL_INTERVAL).await;
                            }
                            result => break result?,
                        }
                    }
                }

                if action.may_navigate() {
                    self.settle(deadline).await;
                }

                Ok(())
            }
            Kind::Navigate(url) => driver.open(&self.context.resolve(url)).await,
            Kind::Back => self.traverse(-1, deadline).await,
            Kind::Forward => self.traverse(1, deadline).await,
            Kind::Refresh => driver.reload().await,
            Kind::Resize(width, height) => driver.resize(*width, *height).await,
            Kind::DialogOpened(expected) => {
                retry(deadline, || async {
                    match driver.dialog().await? {
                        Some(dialog) if dialog.message == *expected => Ok(()),
                        Some(dialog) => Err(format!(
                            "expected a dialog that says `{expected}`, but the open {} dialog says `{}`",
                            dialog.kind, dialog.message
                        )),
                        None => Err(format!("expected a dialog that says `{expected}`, but none is open")),
                    }
                })
                .await
            }
            Kind::AnswerDialog(answer) => {
                let dialog = retry(deadline, || async {
                    match (driver.dialog().await?, answer) {
                        (Some(dialog), Answer::AcceptPrompt(_)) if !dialog.is_prompt() => Err(format!(
                            "expected a prompt to type in, but the open dialog is a {}",
                            dialog.kind
                        )),
                        (Some(dialog), _) => Ok(dialog),
                        (None, Answer::AcceptPrompt(_)) => {
                            Err("expected a prompt to type in, but no dialog is open".to_owned())
                        }
                        (None, _) => Err("expected a dialog to answer, but none is open".to_owned()),
                    }
                })
                .await?;
                let text = match answer {
                    Answer::AcceptPrompt(text) => Some(text.clone()),
                    // OK on a prompt returns what's in its box, which starts with its default text...
                    Answer::Accept if dialog.is_prompt() => Some(dialog.default),
                    Answer::Accept | Answer::Dismiss => None,
                };
                driver
                    .answer_dialog(!matches!(answer, Answer::Dismiss), text.as_deref())
                    .await?;
                self.settle(deadline).await;

                Ok(())
            }
            Kind::EnterFrame(selector) => {
                if driver.frame().is_some() {
                    return Err("a frame inside another frame is out of reach: `agent-browser` only goes into the top page's frames".to_owned());
                }

                let args = json!([selector]);
                let frame = retry(deadline, || driver.page("frame", &args)).await?;

                driver.enter_frame(frame.as_str().unwrap_or_default()).await
            }
            Kind::LeaveFrame => driver.leave_frame().await,
            Kind::SwitchTab(index) => {
                if driver.frame().is_some() {
                    return Err("the test is inside a frame: switch tabs after `within_frame`'s steps".to_owned());
                }

                let id = retry(deadline, || async {
                    let tabs = driver.tabs().await?;
                    tabs.get(*index)
                        .cloned()
                        .ok_or_else(|| format!("expected a tab at index {index}, but {}", open_tabs(tabs.len())))
                })
                .await?;

                driver.switch_tab(&id).await
            }
            Kind::TabCount(expected) => {
                retry(deadline, || async {
                    let count = driver.tabs().await?.len();
                    if count == *expected {
                        Ok(())
                    } else {
                        Err(format!("expected {}, but {}", tabs(*expected), open_tabs(count)))
                    }
                })
                .await
            }
        }
    }

    async fn locate(&self, selector: &str, action: &Action) -> Result<String, Failure> {
        let value = match action {
            Action::Radio(value) => Some(value),
            _ => None,
        };

        self.mark(json!([selector, value, action.needs(), action.target(), false]))
            .await
    }

    async fn mark(&self, args: Value) -> Result<String, Failure> {
        let css = self.context.driver.page("locate", &args).await?;

        Ok(css.as_str().unwrap_or_default().to_owned())
    }

    async fn perform(&self, action: &Action, element: &str, deadline: Instant) -> Result<(), Failure> {
        let driver = &self.context.driver;

        match action {
            Action::Click | Action::Press | Action::Radio(_) => driver.click(element).await,
            Action::RightClick => driver.right_click(element).await,
            Action::Fill(value) => self.fill_field(element, value).await,
            Action::Append(value) => {
                let current = driver.page("value", &json!([element])).await?;
                let value = format!("{}{value}", current.as_str().unwrap_or_default());

                self.fill_field(element, &value).await
            }
            Action::TypeSlowly(value) => {
                driver.page("caretToEnd", &json!([element])).await?;
                for (index, character) in value.chars().enumerate() {
                    if index > 0 {
                        tokio::time::sleep(TYPING_DELAY).await;
                    }
                    match character {
                        '\n' => driver.press("Enter").await?,
                        '\t' => driver.press("Tab").await?,
                        character => driver.type_character(character).await?,
                    }
                }

                Ok(())
            }
            Action::Select(options) => driver.select(element, options).await,
            Action::Check => driver.check(element).await,
            Action::Uncheck => driver.uncheck(element).await,
            Action::Attach(paths) => driver.upload(element, paths).await,
            Action::Hover => driver.hover(element).await,
            Action::Drag(to) => {
                // The last argument keeps the mark of the element being dragged...
                let to = retry(deadline, || self.mark(json!([to, null, "visible", "element", true]))).await?;

                driver.drag(element, &to).await
            }
            Action::Keys(keys) => {
                driver.page("focus", &json!([element])).await?;
                for key in keys {
                    driver.press(&keyboard::chord(key)?).await?;
                }

                Ok(())
            }
        }
    }

    async fn traverse(&self, delta: i32, deadline: Instant) -> Result<(), Failure> {
        // Going back across origins from the first page reaches the tab's blank start page, so go forward again...
        if self.go(delta, deadline).await?
            && delta < 0
            && self.context.driver.eval("location.href").await? == "about:blank"
        {
            self.go(1, deadline).await?;
        }

        Ok(())
    }

    /// Returns whether it went to or from a page of another origin.
    async fn go(&self, delta: i32, deadline: Instant) -> Result<bool, Failure> {
        let driver = &self.context.driver;
        let going = driver.page("traverse", &json!([delta])).await?;
        if going.is_null() {
            return Ok(false);
        }

        let _ = retry(deadline, || driver.page("traversed", &going)).await;

        Ok(going[0].is_null())
    }

    async fn fill_field(&self, element: &str, value: &str) -> Result<(), Failure> {
        let driver = &self.context.driver;

        if driver.page("setValue", &json!([element, value])).await? == Value::Bool(true) {
            return Ok(());
        }

        driver.fill(element, value).await
    }

    /// Wait for the navigation that the last action started, if any. One that the browser saves as a
    /// file never finishes.
    async fn settle(&self, deadline: Instant) {
        let driver = &self.context.driver;
        let args = json!([]);

        let _ = retry(deadline, || async {
            let pending = driver.page("settled", &args).await?;
            let Some(url) = pending["url"].as_str() else {
                return Ok(());
            };
            if driver
                .is_download(url, pending["since"].as_f64().unwrap_or_default())
                .await?
            {
                return driver.page("downloaded", &args).await.map(drop);
            }

            Err("the page is still navigating".to_owned())
        })
        .await;
    }

    async fn fail(&self, title: &str, location: &'static Location<'static>, failure: Failure) -> ! {
        let report = self.report(title, &failure).await;

        if self.context.driver.is_debug() {
            let mut stderr = std::io::stderr();
            let _ = write!(
                stderr,
                "\n{report}\n\nat {location}\n\nThe browser stays open. Press Enter to continue...\n"
            );
            let _ = stderr.flush();
            let _ = tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new())).await;
        }

        panic!("{report}\n\nat {location}");
    }

    async fn report(&self, title: &str, failure: &str) -> String {
        use std::fmt::Write as _;

        let driver = &self.context.driver;
        let mut report = format!("the browser step `{title}` failed: {failure}\n");

        if let Ok(page) = driver.eval("({ url: location.href, title: document.title })").await {
            let _ = write!(report, "\nPage: {}", page["url"].as_str().unwrap_or_default());
            if let Some(title) = page["title"].as_str().filter(|title| !title.is_empty()) {
                let _ = write!(report, " ({title})");
            }
        }
        if let Ok(messages) = driver.console_messages().await
            && !messages.is_empty()
        {
            let _ = write!(report, "\nConsole messages:{}", bullets(&messages));
        }
        if let Ok(errors) = driver.javascript_errors().await
            && !errors.is_empty()
        {
            let _ = write!(report, "\nJavaScript errors:{}", bullets(&errors));
        }

        let reported: Vec<String> = self
            .context
            .reports()
            .iter()
            .map(|error| format!("{error:#}"))
            .collect();
        if !reported.is_empty() {
            let _ = write!(report, "\nErrors the application reported:{}", bullets(&reported));
        }

        // A dialog blocks the page, so a screenshot would never finish and a snapshot fails...
        if matches!(driver.dialog().await, Ok(Some(_))) {
            return report;
        }

        let screenshot = screenshot_path();
        if driver.screenshot(&screenshot).await.is_ok() {
            let _ = write!(report, "\nScreenshot: {}", screenshot.display());
        }

        if let Ok(snapshot) = driver.snapshot().await {
            let lines: Vec<&str> = snapshot.lines().collect();
            let shown = lines.len().min(SNAPSHOT_LINES);

            let _ = write!(report, "\n\nAccessibility snapshot:\n{}", lines[..shown].join("\n"));
            if lines.len() > shown {
                let _ = write!(report, "\n... {} more lines", lines.len() - shown);
            }
        }

        report
    }
}

/// One value or several, as a string or a path, or as an array, slice, or `Vec` of them, for
/// [`select`](InteractsWithBrowser::select), [`attach`](InteractsWithBrowser::attach), and
/// [`keys`](InteractsWithBrowser::keys).
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a value or a list of values",
    label = "expected a value or a list of them",
    note = "pass a value such as `\"Enter\"`, or a list such as `[\"ArrowDown\", \"Enter\"]`"
)]
pub trait IntoValues {
    /// Return the values, in order.
    fn into_values(self) -> Vec<String>;
}

fn value(value: impl AsRef<OsStr>) -> String {
    value.as_ref().to_string_lossy().into_owned()
}

macro_rules! one_value {
    ($($type:ty),*) => {
        $(
            impl IntoValues for $type {
                fn into_values(self) -> Vec<String> {
                    vec![value(self)]
                }
            }
        )*
    };
}

one_value!(&str, String, &String, &Path, PathBuf, &PathBuf);

impl<T: AsRef<OsStr>, const N: usize> IntoValues for [T; N] {
    fn into_values(self) -> Vec<String> {
        self.as_slice().into_values()
    }
}

impl<T: AsRef<OsStr>> IntoValues for Vec<T> {
    fn into_values(self) -> Vec<String> {
        self.as_slice().into_values()
    }
}

impl<T: AsRef<OsStr>> IntoValues for &[T] {
    fn into_values(self) -> Vec<String> {
        self.iter().map(value).collect()
    }
}

impl<T: AsRef<OsStr>, const N: usize> IntoValues for &[T; N] {
    fn into_values(self) -> Vec<String> {
        self.as_slice().into_values()
    }
}

impl<T: AsRef<OsStr>> IntoValues for &Vec<T> {
    fn into_values(self) -> Vec<String> {
        self.as_slice().into_values()
    }
}

fn parse_url(url: &Value) -> Result<Url, Failure> {
    let url = url.as_str().unwrap_or_default();

    Url::parse(url).map_err(|error| format!("the page's URL `{url}` isn't valid: {error}"))
}

fn query_string_has(url: &Url, name: &str, expected: Option<&str>) -> Result<(), Failure> {
    let Some((_, actual)) = url.query_pairs().find(|(key, _)| key == name) else {
        return Err(format!(
            "expected the query string to have `{name}`, but the URL is `{url}`"
        ));
    };

    match expected {
        Some(expected) if actual != expected => Err(format!(
            "expected the query string's `{name}` to be `{expected}`, but it's `{actual}`"
        )),
        _ => Ok(()),
    }
}

fn query_string_missing(url: &Url, name: &str) -> Result<(), Failure> {
    if url.query_pairs().any(|(key, _)| key == name) {
        return Err(format!(
            "expected the query string not to have `{name}`, but the URL is `{url}`"
        ));
    }

    Ok(())
}

fn is_gone(failure: &str, element: &str) -> bool {
    failure.starts_with(&format!("Element not found: {element}"))
        || failure.starts_with(&format!("no element matches `{element}`"))
}

/// Whether a click failed before the mouse was pressed, since another element is in its way.
fn is_missed(failure: &str) -> bool {
    failure.starts_with("a click would miss the element") || failure.contains("' is covered by <")
}

fn tabs(count: usize) -> String {
    format!("{count} tab{}", if count == 1 { "" } else { "s" })
}

fn open_tabs(count: usize) -> String {
    format!("{} {} open", tabs(count), if count == 1 { "is" } else { "are" })
}

fn expect_none(what: &str, found: &[String]) -> Result<(), Failure> {
    if found.is_empty() {
        return Ok(());
    }

    Err(format!(
        "expected no {what}, but found {}:{}",
        found.len(),
        bullets(found)
    ))
}

fn bullets(items: &[String]) -> String {
    items.iter().fold(String::new(), |mut list, item| {
        list.push_str("\n  - ");
        list.push_str(&item.replace('\n', "\n    "));
        list
    })
}

fn directory() -> PathBuf {
    let Some(home) = std::env::home_dir() else {
        panic!("browser tests keep their files in the home directory, which this user doesn't have")
    };
    let directory = home.join(DIRECTORY);

    // Anyone could plant links in a directory they share, so only the user may use it...
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(&directory).unwrap_or_else(|error| {
        panic!(
            "the browser tests' directory `{}` couldn't be created: {error}",
            directory.display()
        )
    });

    directory
}

fn screenshot_path() -> PathBuf {
    let directory = directory().join("screenshots");
    let _ = std::fs::create_dir_all(&directory);
    let name: String = std::thread::current()
        .name()
        .unwrap_or("browser-test")
        .chars()
        .map(|character| {
            if character.is_alphanumeric() || character == '_' {
                character
            } else {
                '-'
            }
        })
        .collect();

    directory.join(format!("{name}.png"))
}
