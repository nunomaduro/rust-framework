# Browser Testing

- [Introduction](#introduction)
- [Installation](#installation)
- [Visiting pages](#visiting-pages)
    - [Acting as a user](#acting-as-a-user)
    - [Cookies](#cookies)
- [Finding elements](#finding-elements)
- [Waiting](#waiting)
- [Interacting with the page](#interacting-with-the-page)
    - [Dialogs](#dialogs)
- [Reading the page](#reading-the-page)
- [Available assertions](#available-assertions)
    - [Content assertions](#content-assertions)
    - [Form assertions](#form-assertions)
    - [URL assertions](#url-assertions)
    - [Console assertions](#console-assertions)
- [Failures and debugging](#failures-and-debugging)
- [Running browser tests](#running-browser-tests)

<a name="introduction"></a>
## Introduction

A browser test opens your application in a real Chrome, uses it as a person would, and checks what the page shows. It runs the page's JavaScript, follows its redirects, and submits its forms, so it tests what an [HTTP test](testing.md#making-requests) can't:

```rust
use app::models::User;
use laravel::testing::prelude::*;

#[laravel::test]
async fn users_can_sign_in(app: Application) -> laravel::Result<()> {
    let user = User::factory().create().await?;

    app.visit("/login")
        .await
        .fill("email", &user.email)
        .fill("password", "password")
        .press("Sign in")
        .assert_path_is("/dashboard")
        .assert_see("Welcome back")
        .await;

    Ok(())
}
```

The method names follow [Pest's browser plugin](https://pestphp.com/docs/browser-testing), in snake case.

<a name="installation"></a>
## Installation

Browser tests drive [Chrome headless shell](https://developer.chrome.com/blog/chrome-headless-shell), a light build of Chrome without a window, through the [`agent-browser`](https://github.com/vercel-labs/agent-browser) command-line tool. They need `agent-browser` 0.38 or newer and Chrome headless shell 159 or newer. Install the versions Laravel is tested with:

```shell
npm i -g agent-browser@0.38.1 && npx @puppeteer/browsers@3.3.3 install chrome-headless-shell@159.0.8154.112 --path ~/.agent-browser/browsers
```

Laravel uses the newest headless shell in `~/.agent-browser/browsers/chrome-headless-shell`. To use one installed elsewhere, set `BROWSER_EXECUTABLE_PATH` to it. A browser test fails with the same instructions when either tool is missing or older than Laravel supports.

On Linux, Chrome needs system libraries that a new machine or container may lack. `agent-browser install --with-deps` installs them, along with `agent-browser`'s full Chrome.

Browser tests always start a browser of their own. They don't read your `agent-browser` configuration files, and they ignore the environment variables that connect `agent-browser` to another browser or restore its state, such as `AGENT_BROWSER_AUTO_CONNECT` and `AGENT_BROWSER_PROFILE`.

To watch a test in a window, as [`BROWSER_HEADED` and `BROWSER_DEBUG`](#failures-and-debugging) do, also install `agent-browser`'s full Chrome with `agent-browser install`. A browser with a window is always that Chrome, so `BROWSER_EXECUTABLE_PATH` doesn't apply to it.

<a name="visiting-pages"></a>
## Visiting pages

`app.visit(url)` returns a page to visit. Awaiting it serves your test's application on a free port of `127.0.0.1`, starts a browser, and opens the page:

```rust
let page = app.visit("/").await;
```

A path, and a URL on `APP_URL`'s origin, go to the test's server. Other URLs open as they are. The pages a test visits share one browser tab, so they share its cookies and session, and a second `visit` replaces the page the first one opened.

The browser's requests reach the test's own application. They see the rows the test created inside [`refresh_database`](testing.md#refreshing-the-database)'s transaction, the [fakes](testing.md#fakes) and [swapped services](testing.md#swapping-services) the test set up, and its [clock](testing.md#time-travel). The requests share the test's one database connection, so they run one query at a time.

Routes and URLs that a request generates, such as a redirect to a named route, use the host and port the browser asked for, so they lead back to the test's server. Values read straight from the configuration, such as `app_url` in a view, keep `APP_URL`.

<a name="acting-as-a-user"></a>
### Acting as a user

To start signed in, call `acting_as` before you await the visit:

```rust
app.visit("/dashboard").acting_as(&user).await.assert_see("Welcome back").await;
```

The browser's first request that starts a session gets one with the user logged in, as `Auth::login` stores it. From then on, the user stays signed in through that session, so signing out in the browser signs the user out.

<a name="cookies"></a>
### Cookies

`cookie` sets a cookie in the browser before the visit. The application reads its plain value, even through the `web` group's cookie encryption:

```rust
app.visit("/").cookie("theme", "dark").await.assert_see("Dark mode").await;
```

<a name="finding-elements"></a>
## Finding elements

Methods that take a selector find elements by the first of these rules that applies:

1. A string that looks like CSS, such as `#total`, `.alert`, or `input[type=email]`, is CSS.
2. `@name` finds elements whose `data-test` or `data-testid` attribute is `name`.
3. Otherwise, the elements whose `id` is the string, then the elements whose `name` is the string, then the elements whose text is exactly the string, such as a button's label.

```rust
page.fill("email", "taylor@example.com") // name="email"
    .click("@save")                       // data-test="save"
    .press("Sign in")                     // the button labeled "Sign in"
    .assert_see_in(".alert", "Saved")     // CSS
    .await;
```

When several elements match, a step uses the first one it can, such as the first visible, enabled one for a click. `press` prefers buttons and links over other elements with the same text, while `click` takes whichever matches first, so use `press` for a button whose label also appears in a heading.

A bare tag name, such as `h1` or `form`, has no CSS punctuation, so it matches an id, a name, or text, as in Pest. Write `:is(h1)` or `main > h1` to use it as CSS. Likewise, text that contains CSS punctuation, such as `Total: 42`, reads as CSS. Elements inside a shadow root aren't found.

<a name="waiting"></a>
## Waiting

Page methods queue steps and return the page, so they chain. Awaiting the page runs the steps in order and returns the page, ready for more steps.

Assertions retry for up to 5 seconds, and so does each step's search for its element. A step therefore waits for content that a script or a slow request adds, without a sleep. Steps that change the page, such as `click`, `press`, `keys`, `drag`, `append`, `type_slowly`, `navigate`, `back`, `forward`, and `refresh`, run once, so a slow page can't make them run twice. When the page replaces their element before they use it, as a re-render can, they find the new one. Before a step clicks, types into, or hovers over an element that a click wouldn't reach where it is, it scrolls the element to the center of every container that scrolls it, as a person would. That reaches an element below the visible part of a scrolling box, or under a fixed bar. A click on a link that wraps across lines clicks its first line that a click reaches, since the center of its box can fall between them. After a click, a key press, or a drag, the page waits for any navigation it started, and `back` and `forward` wait for the page they go to. A link that downloads a file, with a `download` attribute or a response that's an attachment, starts no wait, since the page stays. When a window that a script opened closes itself, as with `window.close()`, the next step closes its tab and goes on in the tab the test goes back to, which is usually the window that opened it.

<a name="interacting-with-the-page"></a>
## Interacting with the page

| Method | What it does |
| --- | --- |
| `click(selector)` | Clicks the element. |
| `right_click(selector)` | Clicks the element with the right mouse button. |
| `press(button)` | Clicks a button or link, such as by its label. |
| `submit()` | Clicks the page's first submit button. |
| `fill(field, value)` | Replaces the field's value. It also sets date, time, color, and range inputs, which can't be typed into. |
| `type_text(field, value)` | Replaces the field's value. Pest calls it `type`, which Rust reserves. |
| `type_slowly(field, value)` | Types one key at a time, 100 milliseconds apart, after the field's value. A line break presses Enter and a tab presses Tab, which moves the focus, as it would for a person. |
| `append(field, value)` | Adds to the end of the field's value. |
| `clear(field)` | Empties the field. |
| `select(field, option)` | Selects options by value or label: `"admin"`, or `["admin", "editor"]`. |
| `check(field)`, `uncheck(field)` | Checks or unchecks a checkbox. |
| `radio(field, value)` | Selects the radio button with that value. |
| `attach(field, path)` | Chooses a file for a file input. A relative path starts at your application's base path. |
| `attach_files(field, paths)` | Chooses several files for a file input that accepts them, such as `["one.jpg", "two.jpg"]`. |
| `keys(selector, keys)` | Focuses the element and presses keys, such as `"Enter"` or `["ArrowDown", "Enter"]`. |
| `hover(selector)` | Moves the mouse over the element. |
| `drag(from, to)` | Drags one element onto another. |
| `navigate(url)` | Opens another URL. |
| `back()`, `forward()`, `refresh()` | Moves through the browser's history, also to a page on another site, or reloads. |
| `resize(width, height)` | Resizes the viewport. |

<a name="dialogs"></a>
### Dialogs

A JavaScript `confirm` or `prompt` blocks the page until someone answers it. `assert_dialog_opened` checks its message, `accept_dialog` presses OK, and `dismiss_dialog` presses Cancel. For a prompt, `type_in_dialog` types the answer first; OK without it returns the text the prompt started with. Each step waits for a dialog to open:

```rust
app.visit("/posts")
    .await
    .press("Delete")
    .assert_dialog_opened("Delete this post?")
    .accept_dialog()
    .assert_see("Post deleted.")
    .press("Rename")
    .type_in_dialog("New title")
    .accept_dialog()
    .await;
```

While a dialog is open, every other step fails at once and names it. An `alert` closes by itself, as if someone had pressed OK, so `assert_dialog_opened` doesn't see it.

<a name="tabs-and-frames"></a>
### Tabs and frames

A click that opens a tab or window, such as a link with `target="_blank"` or a script's `window.open`, takes the test into it. `switch_to_tab` goes on in another of the test's tabs, counting from 0 in the order they opened, and waits for a tab that opens later. `assert_tab_count` checks how many are open:

```rust
app.visit("/")
    .await
    .press("Open the helper")
    .assert_path_is("/helper")
    .switch_to_tab(0)
    .press("Close the helper")
    .assert_tab_count(1)
    .await;
```

Steps and assertions see only the top page, not the pages inside its iframes. `within_frame` runs steps inside an iframe once its page has loaded. They find elements and check text in the frame's page, and their scripts run in it:

```rust
app.visit("/checkout")
    .await
    .within_frame("#payment", |frame| {
        frame.fill("card", "4242 4242 4242 4242").press("Pay").assert_see("Paid")
    })
    .assert_see("Thank you for your order")
    .await;
```

A frame's page must have the test's own origin: a test can't reach inside a page of another origin, or a frame sandboxed without `allow-same-origin`. A frame inside another frame is out of reach too, and so is `drag` inside a frame.

<a name="reading-the-page"></a>
## Reading the page

Getters run the queued steps, then return a value:

```rust
let page = app.visit("/cart").await.click("Add to cart").await;

let total = page.text("#total").await;
let quantity = page.value("quantity").await;
let href = page.attribute("a.checkout", "href").await; // Option<String>
let url = page.url().await;
let html = page.content().await;
let theme = page.script("localStorage.getItem('theme')").await; // serde_json::Value
```

`text`, `value`, and `attribute` wait for their element as assertions do. `script` runs once, and accepts an expression, a function, or a body that starts with `return`.

<a name="downloads"></a>
### Downloads

`download` clicks an element, waits for the file the click downloads, and returns it. The file's `name` is the one the browser saves it under: from the response's `Content-Disposition`, the link's `download` attribute, or its URL. Its `contents` are bytes, and `text()` reads them as text:

```rust
let page = app.visit("/orders").await;
let file = page.download("Export").await;

assert_eq!(file.name, "orders.csv");
assert!(file.text().starts_with("Order,Customer"));
```

It works for a link, a form whose response is an attachment, and a file a script makes, such as from a `Blob`. It waits 5 seconds for the download to start and 30 for it to finish. A plain `click` on a download link doesn't save the file.

<a name="available-assertions"></a>
## Available assertions

<a name="content-assertions"></a>
### Content assertions

`assert_see` and `assert_dont_see` look for visible text anywhere on the page, without regard to letter case or extra whitespace. `assert_see_in`, `assert_dont_see_in`, `assert_see_anything_in`, and `assert_see_nothing_in` look in one element. `assert_title` and `assert_title_contains` check the page's title, and `assert_source_has`, `assert_source_missing`, `assert_source_in_has`, and `assert_source_in_missing` check its HTML.

`assert_count(selector, count)` counts matching elements. `assert_visible`, `assert_missing`, `assert_present`, and `assert_not_present` check whether elements show or exist, and `assert_see_link` and `assert_dont_see_link` check for a link by its text, and ignore other elements with that text. `assert_attribute`, `assert_attribute_missing`, `assert_attribute_contains`, `assert_attribute_doesnt_contain`, `assert_aria_attribute`, and `assert_data_attribute` check an element's attributes. `assert_focused` and `assert_not_focused` check the focus.

`assert_script(expression, expected)` compares the value of JavaScript with `expected` as JSON:

```rust
page.assert_script("window.cart.items.length", 2).await;
```

<a name="form-assertions"></a>
### Form assertions

`assert_value` and `assert_value_is_not` check a field's value, and `assert_selected` and `assert_not_selected` a select box's. `assert_checked`, `assert_not_checked`, and `assert_indeterminate` check checkboxes and radio buttons, and fail for any other element. `assert_radio_selected` and `assert_radio_not_selected` check a group of radio buttons. When a field assertion finds a `<label>` by its text, as `assert_checked("Birds")` does, it checks the field the label is for, the one `check("Birds")` checks. `assert_enabled` and `assert_disabled` check fields, and `assert_button_enabled` and `assert_button_disabled` buttons.

<a name="url-assertions"></a>
### URL assertions

`assert_url_is`, `assert_path_is`, `assert_path_is_not`, `assert_path_begins_with`, `assert_path_ends_with`, and `assert_path_contains` check the page's URL and path. `assert_scheme_is`, `assert_host_is`, and `assert_port_is` check its parts, each with an `_is_not` form, and `assert_fragment_is`, `assert_fragment_begins_with`, and `assert_fragment_is_not` its fragment. `assert_query_string_has(name, value)`, `assert_query_string_present`, and `assert_query_string_missing` check its query string. In the URL, path, scheme, host, port, or fragment that an `_is` assertion expects, `*` matches anything, while the `_is_not` assertions compare exactly:

```rust
page.assert_path_is("/users/*/edit").await;
```

Where Pest takes a route's name, `assert_route` takes its handler and parameters, as [`assert_redirect_to_route`](testing.md#redirect-assertions) does:

```rust
page.assert_route(users::show, user.id).await;
```

<a name="console-assertions"></a>
### Console assertions

`assert_no_javascript_errors` fails when a page of the test threw an uncaught error, and `assert_no_console_logs` when one wrote to the console. Errors and messages only accumulate, so these assertions don't wait.

<a name="failures-and-debugging"></a>
## Failures and debugging

When a step fails, the test panics with the step, why it failed, the page's URL and title, the page's console and JavaScript errors, errors your application reported while serving the browser, the path of a screenshot, and the page's accessibility tree:

```text
the browser step `assert_see("Welcome back")` failed: expected to see `Welcome back`, but it isn't on the page or isn't visible

Page: http://127.0.0.1:41723/login (Sign in)
Screenshot: /home/taylor/.agent-browser/laravel-rust-browsers/screenshots/auth--users_can_sign_in.png

Accessibility snapshot:
- heading "Sign in" [level=1, ref=e1]
- textbox "Email" [ref=e2]: taylor@example.com
- paragraph
  - StaticText "These credentials do not match our records."

at tests/auth.rs:14:10
```

Two environment variables help you look at the browser yourself:

```shell
BROWSER_HEADED=true cargo test users_can_sign_in

BROWSER_DEBUG=true cargo test users_can_sign_in -- --nocapture
```

`BROWSER_HEADED=true` shows the browser window, so it needs a display. `BROWSER_DEBUG=true` also shows it, and keeps it open on a failure until you press Enter.

A page whose steps never ran, because the test didn't await it, fails the test as soon as the page is dropped, so a forgotten `.await` can't pass silently.

<a name="running-browser-tests"></a>
## Running browser tests

Browser tests run with `cargo test`, like your other tests. Laravel runs one browser test per CPU core at once, across every test thread and process, and at most 8, so a large machine doesn't fill its memory with browsers. Set `BROWSER_MAX_SESSIONS` to change the limit. Each test gets a fresh browser context, with its own cookies, storage, and pages, in a browser that the tests of its process share one at a time. A process's browsers stay open between its tests and close themselves after two idle minutes, so the browsers of a run that just ended may still be open when the next run starts its own.

To keep `cargo test` fast, or to run it where Chrome isn't installed, you may put your browser tests in a test target of their own with `test = false`, and run them with `cargo test --test browser`:

```toml
[[test]]
name = "browser"
path = "tests/browser.rs"
test = false
```
