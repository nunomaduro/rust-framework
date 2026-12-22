//! Browser tests: open the application in a real browser, use it, and check what it shows.

mod driver;
mod server;

use std::ffi::OsStr;
use std::fmt;
use std::future::{Future, IntoFuture};
use std::io::Write as _;
use std::ops::Deref;
use std::panic::Location;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use self::driver::Failure;
use self::server::Browser;
use crate::foundation::Application;
use crate::routing::{HandlerId, RouteHandler};
use crate::url::RouteParams;

const TIMEOUT: Duration = Duration::from_secs(5);
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const TYPING_DELAY: Duration = Duration::from_millis(100);
const SNAPSHOT_LINES: usize = 120;
/// Where browser tests keep their files, below the home directory.
const DIRECTORY: &str = ".agent-browser/laravel-rust-browsers";

/// Define steps that each run one of `page.js`'s checks with the method's arguments.
macro_rules! checks {
    ($($(#[$doc:meta])* $name:ident($($argument:ident),*) => $operation:literal;)*) => {
        $(
            $(#[$doc])*
            #[track_caller]
            #[must_use = "a page step does nothing unless the page is awaited"]
            pub fn $name(&self, $($argument: &str),*) -> &Self {
                self.expect(call(stringify!($name), &[$($argument),*]), $operation, json!([$($argument),*]))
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
    /// follow. A path, and a URL on `APP_URL`'s origin, go to that server.
    /// Other URLs open as they are. The pages a test visits share one browser and its cookies.
    ///
    /// The browser's requests reach the test's application, so they see the rows the test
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
        PendingPage {
            page: Page {
                application: self.clone(),
                browser: OnceLock::new(),
                visit: Mutex::new(Some(Visit {
                    url: url.as_ref().to_owned(),
                    login: None,
                    cookies: Vec::new(),
                    location: Location::caller(),
                })),
                steps: Mutex::new(Vec::new()),
            },
        }
    }
}

/// A page to visit, from [`Application::visit`].
///
/// Its own methods sign in a user or add cookies. It also has every method of [`Page`], so the
/// page's steps chain straight after the visit, and one `.await` opens the page and runs them:
///
/// ```no_run
/// # use laravel::testing::prelude::*;
/// # async fn test(app: Application) {
/// app.visit("/").cookie("theme", "dark").assert_see("Dark mode").await;
/// # }
/// ```
///
/// Awaiting the visit itself returns the [`Page`], to use it more than once.
#[derive(Debug)]
#[must_use = "a visit does nothing unless awaited"]
pub struct PendingPage {
    page: Page,
}

/// What opens a page: its URL, and the user and cookies it starts with.
struct Visit {
    url: String,
    login: Option<Map<String, Value>>,
    cookies: Vec<(String, String)>,
    location: &'static Location<'static>,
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
            .page
            .application
            .encrypter()
            .unwrap_or_else(|error| panic!("`acting_as` signs the user's session with `APP_KEY`: {error}"));
        self.visit().login = Some(crate::auth::login_session(user, encrypter));
        self
    }

    /// Visit the page with a cookie, which the application reads as `value` even when its
    /// middleware decrypts cookies, as [`TestRequest::cookie`](super::TestRequest::cookie) does.
    pub fn cookie(mut self, name: &str, value: impl AsRef<str>) -> Self {
        self.visit().cookies.push((name.to_owned(), value.as_ref().to_owned()));
        self
    }

    fn visit(&mut self) -> &mut Visit {
        let visit = self.page.visit.get_mut().unwrap_or_else(PoisonError::into_inner);

        visit.as_mut().expect("a pending page hasn't been visited")
    }
}

/// The page's steps, which queue after the visit.
impl Deref for PendingPage {
    type Target = Page;

    fn deref(&self) -> &Page {
        &self.page
    }
}

impl IntoFuture for PendingPage {
    type Output = Page;
    type IntoFuture = Pin<Box<dyn Future<Output = Page> + Send>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.page.run_queued().await;
            self.page
        })
    }
}

/// A page in the test's browser, from [`Application::visit`].
///
/// Its methods queue steps, such as clicking a button or asserting a text, and return the page,
/// so steps chain. Awaiting the chain runs its steps in order, and the page is ready for more:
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
/// so a slow page can't make them run twice. When the page replaces their element before they
/// use it, as a re-render can, they find the new one. After a click, the page waits for any
/// navigation the click started, and [`back`](Self::back) and [`forward`](Self::forward) wait
/// for the page they go to.
///
/// # Panics
///
/// Awaiting the page panics on the first step that fails. The message shows the step, why it
/// failed, the page's URL, its console and JavaScript errors, errors the application reported
/// while serving the browser, a screenshot's path, and the page's accessibility tree.
///
/// Dropping a page whose visit or steps never ran panics too, so a forgotten `.await` fails the
/// test.
pub struct Page {
    application: Application,
    /// The test's browser, from the first `.await` on.
    browser: OnceLock<Arc<Browser>>,
    /// The visit that opens the page, until it runs.
    visit: Mutex<Option<Visit>>,
    steps: Mutex<Vec<Step>>,
}

impl fmt::Debug for Page {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Page")
            .field("origin", &self.browser.get().map(|browser| browser.origin.as_str()))
            .finish_non_exhaustive()
    }
}

struct Step {
    title: String,
    location: &'static Location<'static>,
    kind: Kind,
}

enum Kind {
    Check { operation: &'static str, args: Value },
    Script { script: String, expected: Value },
    Execute(String),
    JavascriptErrors,
    ConsoleLogs,
    Act { selector: String, action: Action },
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

/// How a step answers the open dialog.
enum Answer {
    /// OK, which a prompt takes with the text it started with.
    Accept,
    /// OK on a prompt, with this text.
    AcceptPrompt(String),
    /// Cancel.
    Dismiss,
}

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
    /// What the element must be before the action uses it, as `page.js` names it.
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

/// Run `attempt` until it succeeds or the deadline passes, and return its last result.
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

/// JavaScript that evaluates `source`, which may be an expression, a function, or a body that
/// starts with `return`.
fn javascript(source: &str) -> String {
    let source = source.trim();

    if source == "return" || source.starts_with("return ") {
        format!("(async () => {{ {source} }})()")
    } else {
        format!("(async () => {{ const value = ({source}); return typeof value === 'function' ? value() : value; }})()")
    }
}

/// A step as the test wrote it, such as `assert_see_in("#cart", "1 item")`.
fn call(name: &str, arguments: &[&str]) -> String {
    let arguments: Vec<String> = arguments.iter().map(|argument| format!("{argument:?}")).collect();

    format!("{name}({})", arguments.join(", "))
}

/// Steps that check what the page shows. Each retries until it passes or 5 seconds pass.
impl Page {
    #[track_caller]
    fn expect(&self, title: String, operation: &'static str, args: Value) -> &Self {
        self.then(title, Kind::Check { operation, args })
    }

    checks! {
        /// Assert that the page's title is `title`.
        assert_title(title) => "title";
        /// Assert that the page's title contains `text`.
        assert_title_contains(text) => "titleContains";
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
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_count(&self, selector: &str, count: usize) -> &Self {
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
    pub fn assert_script(&self, expression: &str, expected: impl Serialize) -> &Self {
        let expected = serde_json::to_value(expected).expect("the expected value should serialize");
        self.then(
            format!("assert_script({expression:?}, {expected})"),
            Kind::Script {
                script: javascript(expression),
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
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_aria_attribute(&self, selector: &str, attribute: &str, value: &str) -> &Self {
        self.expect(
            format!("assert_aria_attribute({selector:?}, {attribute:?}, {value:?})"),
            "hasAttribute",
            json!([selector, format!("aria-{attribute}"), value]),
        )
    }

    /// Assert that the element matching `selector` has `data-{attribute}` set to `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_data_attribute(&self, selector: &str, attribute: &str, value: &str) -> &Self {
        self.expect(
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

    /// Assert that no JavaScript error was thrown on the test's pages so far.
    ///
    /// Errors only accumulate, so this assertion doesn't retry.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_no_javascript_errors(&self) -> &Self {
        self.then("assert_no_javascript_errors()".to_owned(), Kind::JavascriptErrors)
    }

    /// Assert that the test's pages haven't written to the console so far.
    ///
    /// Messages only accumulate, so this assertion doesn't retry.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_no_console_logs(&self) -> &Self {
        self.then("assert_no_console_logs()".to_owned(), Kind::ConsoleLogs)
    }

    /// Assert that a JavaScript `confirm` or `prompt` dialog that says `message` is open. Waits
    /// for it, as the other assertions do.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_dialog_opened(&self, message: &str) -> &Self {
        self.then(
            call("assert_dialog_opened", &[message]),
            Kind::DialogOpened(message.to_owned()),
        )
    }
}

/// Steps that answer a JavaScript `confirm` or `prompt` dialog, which blocks the page until it's
/// answered. Each waits for a dialog to open. `alert` dialogs close by themselves.
impl Page {
    /// Close the open dialog with its OK button. A prompt returns the text it started with.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn accept_dialog(&self) -> &Self {
        self.then("accept_dialog()".to_owned(), Kind::AnswerDialog(Answer::Accept))
    }

    /// Type `text` into the open prompt and close it with its OK button, so the prompt returns
    /// `text`. Fails when the open dialog is a `confirm`, which has nowhere to type.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn accept_prompt(&self, text: impl AsRef<str>) -> &Self {
        let text = text.as_ref();

        self.then(
            call("accept_prompt", &[text]),
            Kind::AnswerDialog(Answer::AcceptPrompt(text.to_owned())),
        )
    }

    /// Close the open dialog with its Cancel button.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn dismiss_dialog(&self) -> &Self {
        self.then("dismiss_dialog()".to_owned(), Kind::AnswerDialog(Answer::Dismiss))
    }
}

/// Steps for the test's tabs and frames. A click that opens a tab or window goes on in it, and
/// these go back to another one, or into a frame.
impl Page {
    /// Go on in the test's tab at `index`, counting from 0 in the order the tabs opened. Waits
    /// for a tab that opens later.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn switch_to_tab(&self, index: usize) -> &Self {
        self.then(format!("switch_to_tab({index})"), Kind::SwitchTab(index))
    }

    /// Assert that the test has `count` tabs and windows open.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_tab_count(&self, count: usize) -> &Self {
        self.then(format!("assert_tab_count({count})"), Kind::TabCount(count))
    }

    /// Run `steps` inside the iframe matching `selector`, once its page has loaded. They find
    /// elements and check text in the frame's page, and their scripts run in it. The frame's page
    /// must have the test's own origin, and can't be a frame inside another frame.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(app: Application) {
    /// app.visit("/checkout")
    ///     .await
    ///     .within_frame("#payment", |frame| frame.fill("card", "4242 4242 4242 4242").press("Pay"))
    ///     .assert_see("Paid")
    ///     .await;
    /// # }
    /// ```
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn within_frame(&self, selector: &str, steps: impl FnOnce(&Self) -> &Self) -> &Self {
        let title = call("within_frame", &[selector]);
        let inside = steps(self.then(title.clone(), Kind::EnterFrame(selector.to_owned())));

        inside.then(format!("the end of {title}"), Kind::LeaveFrame)
    }
}

/// Steps that check the page's URL. Each retries until it passes or 5 seconds pass.
///
/// In the URL, scheme, host, path, or fragment that an `_is` assertion expects, `*` matches
/// anything, as in `assert_path_is("/users/*/edit")`. The `_is_not` assertions compare exactly.
impl Page {
    checks! {
        /// Assert that the page's URL, without its query string and fragment, is `url`. A `url`
        /// that starts with `/` compares only the path.
        assert_url_is(url) => "urlIs";
        /// Assert that the page's URL scheme is `scheme`, such as `http`.
        assert_scheme_is(scheme) => "schemeIs";
        /// Assert that the page's URL scheme isn't `scheme`.
        assert_scheme_is_not(scheme) => "schemeIsNot";
        /// Assert that the page's host is `host`, such as `127.0.0.1`.
        assert_host_is(host) => "hostIs";
        /// Assert that the page's host isn't `host`.
        assert_host_is_not(host) => "hostIsNot";
    }

    /// Assert that the page's port is `port`. A URL without a port has its scheme's default
    /// port.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_port_is(&self, port: u16) -> &Self {
        self.expect(format!("assert_port_is({port})"), "portIs", json!([port.to_string()]))
    }

    /// Assert that the page's port isn't `port`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_port_is_not(&self, port: u16) -> &Self {
        self.expect(
            format!("assert_port_is_not({port})"),
            "portIsNot",
            json!([port.to_string()]),
        )
    }

    checks! {
        /// Assert that the page's path is `path`, such as `/dashboard`.
        assert_path_is(path) => "pathIs";
        /// Assert that the page's path isn't `path`.
        assert_path_is_not(path) => "pathIsNot";
        /// Assert that the page's path begins with `path`.
        assert_path_begins_with(path) => "pathBeginsWith";
        /// Assert that the page's path ends with `path`.
        assert_path_ends_with(path) => "pathEndsWith";
        /// Assert that the page's path contains `path`.
        assert_path_contains(path) => "pathContains";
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
    pub fn assert_route<H, T>(&self, handler: H, parameters: impl RouteParams) -> &Self
    where
        H: RouteHandler<T>,
    {
        let routes = self.application.routes();
        let destination = routes
            .destination(
                HandlerId::of(handler),
                parameters.into_params(),
                // Only the path is compared, so any origin does.
                "http://127.0.0.1",
            )
            .unwrap_or_else(|error| panic!("{error}"));
        let path = destination.path.split(['?', '#']).next().unwrap_or("/").to_owned();

        self.expect(format!("assert_route({path:?})"), "pathIs", json!([path]))
    }

    checks! {
        /// Assert that the page's query string has `name` set to `value`.
        assert_query_string_has(name, value) => "queryStringHas";
    }

    /// Assert that the page's query string has `name`, with any value.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn assert_query_string_present(&self, name: &str) -> &Self {
        self.expect(
            format!("assert_query_string_present({name:?})"),
            "queryStringHas",
            json!([name, null]),
        )
    }

    checks! {
        /// Assert that the page's query string doesn't have `name`.
        assert_query_string_missing(name) => "queryStringMissing";
        /// Assert that the page's URL fragment, after its `#`, is `fragment`.
        assert_fragment_is(fragment) => "fragmentIs";
        /// Assert that the page's URL fragment begins with `fragment`.
        assert_fragment_begins_with(fragment) => "fragmentBeginsWith";
        /// Assert that the page's URL fragment isn't `fragment`.
        assert_fragment_is_not(fragment) => "fragmentIsNot";
    }
}

/// Steps that use the page as a person would.
///
/// Each step waits for its element, such as for a button to be visible and enabled before a
/// click. Steps that type, select, check, or hover retry until they succeed, since repeating them
/// is harmless. Clicks, key presses, drags, `append`, and `type_in_slowly` run once.
impl Page {
    #[track_caller]
    fn act(&self, title: String, selector: &str, action: Action) -> &Self {
        self.then(
            title,
            Kind::Act {
                selector: selector.to_owned(),
                action,
            },
        )
    }

    /// Click the element matching `selector`, such as a link's text, first scrolling it into
    /// view inside any container that scrolls it. Waits for any navigation the click starts.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn click(&self, selector: &str) -> &Self {
        self.act(call("click", &[selector]), selector, Action::Click)
    }

    /// Click the element matching `selector` with the right mouse button.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn right_click(&self, selector: &str) -> &Self {
        self.act(call("right_click", &[selector]), selector, Action::RightClick)
    }

    /// Press the button matching `button`, such as its label. Among the elements that match, a
    /// button or link wins, so a heading with the same text doesn't get the click.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn press(&self, button: &str) -> &Self {
        self.act(call("press", &[button]), button, Action::Press)
    }

    /// Submit the page's form by clicking its first submit button.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn submit(&self) -> &Self {
        self.act("submit()".to_owned(), "[type=\"submit\"]", Action::Click)
    }

    /// Replace the value of the field matching `field` with `value`. Date, time, color, and range
    /// inputs, which can't be typed into, get the value as a person picking it would give it.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn fill(&self, field: &str, value: impl AsRef<str>) -> &Self {
        let value = value.as_ref();

        self.act(call("fill", &[field, value]), field, Action::Fill(value.to_owned()))
    }

    /// Replace the value of the field matching `field` with `value`, as [`fill`](Self::fill) does.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn type_in(&self, field: &str, value: impl AsRef<str>) -> &Self {
        let value = value.as_ref();

        self.act(call("type_in", &[field, value]), field, Action::Fill(value.to_owned()))
    }

    /// Type `value` into the field matching `field` one key at a time, 100 milliseconds apart,
    /// after what the field already holds. A line break presses Enter and a tab presses Tab, which
    /// moves the focus to the next field.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn type_in_slowly(&self, field: &str, value: impl AsRef<str>) -> &Self {
        let value = value.as_ref();

        self.act(
            call("type_in_slowly", &[field, value]),
            field,
            Action::TypeSlowly(value.to_owned()),
        )
    }

    /// Add `value` to the end of the value of the field matching `field`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn append(&self, field: &str, value: impl AsRef<str>) -> &Self {
        let value = value.as_ref();

        self.act(call("append", &[field, value]), field, Action::Append(value.to_owned()))
    }

    /// Empty the field matching `field`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn clear(&self, field: &str) -> &Self {
        self.act(call("clear", &[field]), field, Action::Fill(String::new()))
    }

    /// Select options in the select box matching `field`, by their values or labels, such as
    /// `"admin"` or, for a multiple select box, `["admin", "editor"]`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn select(&self, field: &str, options: impl IntoValues) -> &Self {
        let options = options.into_values();

        self.act(
            format!("select({field:?}, {options:?})"),
            field,
            Action::Select(options),
        )
    }

    /// Check the checkbox matching `field`. To pick one checkbox of a group, use CSS, such as
    /// `input[name="roles[]"][value=admin]`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn check(&self, field: &str) -> &Self {
        self.act(call("check", &[field]), field, Action::Check)
    }

    /// Uncheck the checkbox matching `field`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn uncheck(&self, field: &str) -> &Self {
        self.act(call("uncheck", &[field]), field, Action::Uncheck)
    }

    /// Select the radio button matching `field` whose value is `value`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn radio(&self, field: &str, value: &str) -> &Self {
        self.act(call("radio", &[field, value]), field, Action::Radio(value.to_owned()))
    }

    /// Choose files for the file input matching `field`, as one path or, for an input that
    /// accepts several, as `<input type="file" multiple>` does, a list such as
    /// `["one.jpg", "two.jpg"]`. A relative path resolves against the application's base path.
    /// The input may be hidden, as styled file inputs often are.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn attach(&self, field: &str, paths: impl IntoValues) -> &Self {
        let base = &self.application.config().app.base_path;
        let paths: Vec<String> = paths
            .into_values()
            .into_iter()
            .map(|path| base.join(path).display().to_string())
            .collect();

        self.act(format!("attach({field:?}, {paths:?})"), field, Action::Attach(paths))
    }

    /// Focus the element matching `selector` and press each key, such as `"Enter"`, `"a"`, or
    /// `"Control+a"`. Waits for any navigation the keys start.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn keys(&self, selector: &str, keys: impl IntoValues) -> &Self {
        let keys = keys.into_values();

        self.act(format!("keys({selector:?}, {keys:?})"), selector, Action::Keys(keys))
    }

    /// Move the mouse over the element matching `selector`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn hover(&self, selector: &str) -> &Self {
        self.act(call("hover", &[selector]), selector, Action::Hover)
    }

    /// Drag the element matching `from` onto the element matching `to`.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn drag(&self, from: &str, to: &str) -> &Self {
        self.act(call("drag", &[from, to]), from, Action::Drag(to.to_owned()))
    }

    /// Run JavaScript in the page once, for what it does, and ignore its value. The script may be
    /// an expression, a function, or a body that starts with `return`. A promise is awaited. To
    /// read the script's value, use [`script`](Self::script).
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(page: laravel::testing::Page) {
    /// page.execute("window.scrollTo(0, 0)").click("Load more").await;
    /// # }
    /// ```
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn execute(&self, script: &str) -> &Self {
        self.then(call("execute", &[script]), Kind::Execute(javascript(script)))
    }

    /// Open another URL in the page. A path, and a URL on `APP_URL`'s origin, go to the test's
    /// server, as with [`Application::visit`].
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn navigate(&self, url: impl AsRef<str>) -> &Self {
        let url = url.as_ref();

        self.then(call("navigate", &[url]), Kind::Navigate(url.to_owned()))
    }

    /// Go back to the previous page in the browser's history. Waits for the page it goes to.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn back(&self) -> &Self {
        self.then("back()".to_owned(), Kind::Back)
    }

    /// Go forward to the next page in the browser's history. Waits for the page it goes to.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn forward(&self) -> &Self {
        self.then("forward()".to_owned(), Kind::Forward)
    }

    /// Reload the page.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn refresh(&self) -> &Self {
        self.then("refresh()".to_owned(), Kind::Refresh)
    }

    /// Resize the browser's viewport to `width` by `height` pixels.
    #[track_caller]
    #[must_use = "a page step does nothing unless the page is awaited"]
    pub fn resize(&self, width: u32, height: u32) -> &Self {
        self.then(format!("resize({width}, {height})"), Kind::Resize(width, height))
    }
}

/// Methods that read the page. Each runs the page's queued steps first, and panics as a failed
/// step does when it can't read the page. The getters that read an element wait for it for up to
/// 5 seconds.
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
    /// value's JSON. The script may be an expression, a function, or a body that starts with
    /// `return`. A promise is awaited.
    ///
    /// ```no_run
    /// # use laravel::testing::prelude::*;
    /// # async fn test(page: laravel::testing::Page) {
    /// let theme: String = page.script("localStorage.getItem('theme')").await;
    /// let items: Vec<String> = page.script("window.cart.items.map((item) => item.name)").await;
    /// # }
    /// ```
    ///
    /// To run a script only for what it does, use [`execute`](Self::execute).
    #[track_caller]
    pub fn script<T: DeserializeOwned>(&self, script: &str) -> impl Future<Output = T> + Send + '_ {
        let location = Location::caller();
        let title = format!("script({script:?})");
        let source = javascript(script);

        async move {
            self.run_queued().await;
            let failure = match self.browser().driver.eval(&source).await {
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
        self.run_queued().await;
        let deadline = Instant::now() + TIMEOUT;
        let driver = &self.browser().driver;
        match retry(deadline, || driver.page(operation, &args)).await {
            Ok(value) => value,
            Err(failure) => self.fail(&title, location, failure).await,
        }
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let visit = self.visit.get_mut().unwrap_or_else(PoisonError::into_inner);
        let steps = self.steps.get_mut().unwrap_or_else(PoisonError::into_inner);
        let pending = match (visit, steps.first()) {
            (Some(visit), _) => Some((call("visit", &[&visit.url]), visit.location)),
            (None, Some(step)) => Some((step.title.clone(), step.location)),
            (None, None) => None,
        };

        if let Some((title, location)) = pending
            && !std::thread::panicking()
        {
            panic!(
                "the browser step `{title}` never ran: await the page to run its steps, as in `page.assert_see(\"Saved\").await`\n\nat {location}"
            );
        }
    }
}

impl<'a> IntoFuture for &'a Page {
    type Output = Self;
    type IntoFuture = Pin<Box<dyn Future<Output = Self> + Send + 'a>>;

    fn into_future(self) -> Self::IntoFuture {
        Box::pin(async move {
            self.run_queued().await;
            self
        })
    }
}

impl Page {
    #[track_caller]
    fn then(&self, title: String, kind: Kind) -> &Self {
        self.steps().push(Step {
            title,
            location: Location::caller(),
            kind,
        });
        self
    }

    fn steps(&self) -> MutexGuard<'_, Vec<Step>> {
        self.steps.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The test's browser, which the visit starts before any step runs.
    fn browser(&self) -> &Browser {
        self.browser
            .get()
            .expect("the visit should open the browser before a step uses it")
    }

    /// Run the visit, when it hasn't run yet: start the browser and open the page.
    async fn open(&self) {
        let visit = self.visit.lock().unwrap_or_else(PoisonError::into_inner).take();
        let Some(visit) = visit else {
            return;
        };

        if let Err(error) = self.application.boot().await {
            panic!("{error}\n\nat {}", visit.location);
        }
        if let Err(problems) = self.application.check_auth_pages() {
            panic!("{problems}");
        }

        let browser = Browser::of(&self.application).await;
        let browser = self.browser.get_or_init(|| browser);
        let title = call("visit", &[&visit.url]);

        if let Some(login) = visit.login {
            browser.login(login);
        }
        for (name, value) in &visit.cookies {
            if let Err(failure) = browser.cookie(name, value).await {
                self.fail(&title, visit.location, failure).await;
            }
        }
        if let Err(failure) = browser.driver.open(&browser.resolve(&visit.url)).await {
            self.fail(&title, visit.location, failure).await;
        }
    }

    async fn run_queued(&self) {
        self.open().await;

        let steps = std::mem::take(&mut *self.steps());
        for step in steps {
            if let Err(failure) = self.run(&step).await {
                self.fail(&step.title, step.location, failure).await;
            }
        }
    }

    async fn run(&self, step: &Step) -> Result<(), Failure> {
        let deadline = Instant::now() + TIMEOUT;
        let driver = &self.browser().driver;

        match &step.kind {
            Kind::Check { operation, args } => retry(deadline, || driver.page(operation, args)).await.map(drop),
            Kind::Script { script, expected } => {
                retry(deadline, || async {
                    let actual = driver.eval(script).await?;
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
            Kind::Execute(script) => driver.eval(script).await.map(drop),
            Kind::JavascriptErrors => expect_none("JavaScript errors", &driver.javascript_errors().await?),
            Kind::ConsoleLogs => expect_none("console messages", &driver.console_messages().await?),
            Kind::Act { selector, action } => {
                if let Action::Attach(paths) = action
                    && let Some(path) = paths.iter().find(|path| !Path::new(path).is_file())
                {
                    return Err(format!("the file `{path}` doesn't exist"));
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
                            // A re-render replaced the element before the action ran, so find the new one...
                            Err(failure) if is_gone(&failure, &element) && Instant::now() < deadline => {}
                            result => break result?,
                        }
                    }
                }
                if action.may_navigate() {
                    self.settle(deadline).await;
                }

                Ok(())
            }
            Kind::Navigate(url) => driver.open(&self.browser().resolve(url)).await,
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
                // Answering a confirm may submit a form or follow a link...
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

    /// Mark the element that `selector` finds for `action`, and return the CSS that selects it.
    async fn locate(&self, selector: &str, action: &Action) -> Result<String, Failure> {
        let value = match action {
            Action::Radio(value) => Some(value),
            _ => None,
        };
        let press = matches!(action, Action::Press);

        self.mark(json!([selector, value, action.needs(), press, false])).await
    }

    /// Run `page.js`'s `locate` with `args`.
    async fn mark(&self, args: Value) -> Result<String, Failure> {
        let css = self.browser().driver.page("locate", &args).await?;

        Ok(css.as_str().unwrap_or_default().to_owned())
    }

    async fn perform(&self, action: &Action, element: &str, deadline: Instant) -> Result<(), Failure> {
        let driver = &self.browser().driver;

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
                let to = retry(deadline, || self.mark(json!([to, null, "visible", false, true]))).await?;

                driver.drag(element, &to).await
            }
            Action::Keys(keys) => {
                driver.focus(element).await?;
                for key in keys {
                    driver.press(key).await?;
                }

                Ok(())
            }
        }
    }

    /// Go `delta` pages through the browser's history, once, and wait for the page it goes to.
    async fn traverse(&self, delta: i32, deadline: Instant) -> Result<(), Failure> {
        // Going back across origins from the first page reaches the tab's blank start page, so go forward again...
        if self.go(delta, deadline).await?
            && delta < 0
            && self.browser().driver.eval("location.href").await? == "about:blank"
        {
            self.go(1, deadline).await?;
        }

        Ok(())
    }

    /// Run `page.js`'s `traverse`, wait for the page it goes to, and return whether it went past the Navigation API,
    /// to or from a page of another origin.
    async fn go(&self, delta: i32, deadline: Instant) -> Result<bool, Failure> {
        let driver = &self.browser().driver;
        let going = driver.page("traverse", &json!([delta])).await?;
        if going.is_null() {
            return Ok(false);
        }

        let _ = retry(deadline, || driver.page("traversed", &going)).await;

        Ok(going[0].is_null())
    }

    /// Fill the field, which `page.js` does itself when typing can't, as for a date input.
    async fn fill_field(&self, element: &str, value: &str) -> Result<(), Failure> {
        let driver = &self.browser().driver;

        if driver.page("setValue", &json!([element, value])).await? == Value::Bool(true) {
            return Ok(());
        }

        driver.fill(element, value).await
    }

    /// Wait for the navigation that the last action started, if any. A navigation whose response the browser saves as
    /// a file never finishes, and the page stays.
    async fn settle(&self, deadline: Instant) {
        let driver = &self.browser().driver;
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

        if self.browser().driver.is_debug() {
            let mut stderr = std::io::stderr();
            let _ = write!(
                stderr,
                "\n{report}\n\nat {location}\n\nThe browser stays open. Press Enter to continue...\n"
            );
            let _ = stderr.flush();
            // The server keeps answering the browser while the test waits...
            let _ = tokio::task::spawn_blocking(|| std::io::stdin().read_line(&mut String::new())).await;
        }

        panic!("{report}\n\nat {location}");
    }

    async fn report(&self, title: &str, failure: &str) -> String {
        use std::fmt::Write as _;

        let driver = &self.browser().driver;
        let mut report = format!("the browser step `{title}` failed: {failure}\n");

        if let Ok(page) = driver.eval("({ url: location.href, title: document.title })").await {
            let _ = write!(report, "\nPage: {}", page["url"].as_str().unwrap_or_default());
            if let Some(title) = page["title"].as_str().filter(|title| !title.is_empty()) {
                let _ = write!(report, " ({title})");
            }
        }
        if let Ok(messages) = driver.console_errors().await
            && !messages.is_empty()
        {
            let _ = write!(report, "\nConsole errors:{}", bullets(&messages));
        }
        if let Ok(errors) = driver.javascript_errors().await
            && !errors.is_empty()
        {
            let _ = write!(report, "\nJavaScript errors:{}", bullets(&errors));
        }
        let reported: Vec<String> = self
            .browser()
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
/// [`Page::select`], [`Page::attach`], and [`Page::keys`].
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

/// Whether `failure` says that the marked `element` left the page before the action could use it,
/// as `agent-browser` and `page.js` report it.
fn is_gone(failure: &str, element: &str) -> bool {
    failure.starts_with(&format!("Element not found: {element}"))
        || failure.starts_with(&format!("no element matches `{element}`"))
}

/// `count` tabs, as in `2 tabs`.
fn tabs(count: usize) -> String {
    format!("{count} tab{}", if count == 1 { "" } else { "s" })
}

/// That `count` tabs are open, as in `1 tab is open`.
fn open_tabs(count: usize) -> String {
    format!("{} {} open", tabs(count), if count == 1 { "is" } else { "are" })
}

/// Fail when the test's pages have any of `what`, such as console messages.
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

/// The directory of the browser slots, the failure screenshots, and `agent-browser`'s configuration.
fn directory() -> PathBuf {
    let Some(home) = std::env::home_dir() else {
        panic!("browser tests keep their files in the home directory, which this user doesn't have")
    };
    let directory = home.join(DIRECTORY);

    // Only the user may use it, since anyone could plant links in a directory they share, such as `/tmp`...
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
