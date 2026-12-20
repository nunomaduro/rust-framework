use std::time::{Duration, Instant};

use laravel::Application;
use laravel::axum::response::Html;
use serde_json::json;

use crate::browser_support::{browse, html, routes};
use crate::support::TempDir;

#[test]
fn may_append_text_to_an_input_field() {
    browse(
        html(r#"<input id="name" name="name" type="text" value="John">"#),
        async |app: Application| {
            let page = app.visit("/").await.append("name", " Doe").await;
            assert_eq!(page.value("#name").await, "John Doe");
        },
    );
}

#[test]
fn may_append_text_to_an_empty_input_field() {
    browse(
        html(r#"<input id="name" name="name" type="text">"#),
        async |app: Application| {
            let page = app.visit("/").await.append("#name", "John Doe").await;
            assert_eq!(page.value("#name").await, "John Doe");
        },
    );
}

#[test]
fn may_append_text_to_a_textarea() {
    browse(
        html(r#"<textarea id="message" name="message">Hello</textarea>"#),
        async |app: Application| {
            let page = app.visit("/").await.append("#message", " World").await;
            assert_eq!(page.value("#message").await, "Hello World");
        },
    );
}

#[test]
fn may_clear_an_input_field() {
    browse(
        html(r#"<input id="name" name="name" type="text" value="John Doe">"#),
        async |app: Application| {
            let page = app.visit("/").await.clear("#name").await;
            assert_eq!(page.value("#name").await, "");
        },
    );
}

#[test]
fn may_clear_a_textarea() {
    browse(
        html(r#"<textarea id="message" name="message">Hello World</textarea>"#),
        async |app: Application| {
            let page = app.visit("/").await.clear("#message").await;
            assert_eq!(page.value("#message").await, "");
        },
    );
}

#[test]
fn may_clear_a_field_and_then_type_new_text() {
    browse(
        html(r#"<input id="name" name="name" type="text" value="John Doe">"#),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .clear("#name")
                .type_text("#name", "Jane Smith")
                .await;
            assert_eq!(page.value("#name").await, "Jane Smith");
        },
    );
}

#[test]
fn may_fill_text_in_an_input_field_and_a_textarea() {
    browse(
        html(r#"<input id="name" name="name" type="text"><textarea id="message" name="message"></textarea>"#),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .fill("#name", "John Doe")
                .fill("#message", "Hello World")
                .await;
            assert_eq!(page.value("#name").await, "John Doe");
            assert_eq!(page.value("#message").await, "Hello World");
        },
    );
}

#[test]
fn fill_replaces_what_the_field_holds() {
    browse(
        html(r#"<input id="name" name="name" type="text" value="Initial Value">"#),
        async |app: Application| {
            let page = app.visit("/").await.fill("#name", "John Doe").await;
            assert_eq!(page.value("#name").await, "John Doe");
        },
    );
}

#[test]
fn fill_sets_a_value_that_looks_like_an_option() {
    browse(
        html(r#"<input id="name" name="name" type="text">"#),
        async |app: Application| {
            let page = app.visit("/").await.fill("name", "--help").await;
            assert_eq!(page.value("#name").await, "--help");

            let page = page.fill("name", "-v").await;
            assert_eq!(page.value("#name").await, "-v");
        },
    );
}

/// A page that replaces the element a step marks with a copy, once, as a re-render between the
/// step finding the element and using it does.
const RE_RENDERS: &str = r#"<button onclick="window.presses = (window.presses ?? 0) + 1; document.getElementById('clicks').textContent = `clicked ${window.presses}`">Go</button>
<p id="clicks"></p>
<script>
    new MutationObserver((records) => {
        for (const { target } of records) {
            if (!target.hasAttribute('data-laravel-browser') || target.dataset.replaced) continue;
            const fresh = target.cloneNode(true);
            fresh.removeAttribute('data-laravel-browser');
            fresh.dataset.replaced = 'yes';
            setTimeout(() => target.replaceWith(fresh), 0);
        }
    }).observe(document.body, { subtree: true, attributes: true, attributeFilter: ['data-laravel-browser'] });
</script>"#;

#[test]
fn a_click_finds_its_element_again_when_the_page_re_renders_it() {
    browse(html(RE_RENDERS), async |app: Application| {
        app.visit("/")
            .await
            .click("Go")
            .assert_see_in("#clicks", "clicked 1")
            .assert_script("window.presses", 1)
            .await;
    });
}

/// Forty buttons in a box that shows about ten. The twelfth is inside the window's viewport but
/// below the box's visible part, so only scrolling the box reaches it.
const SCROLL_BOX: &str = r#"<div id="box" style="height: 200px; overflow: auto">
    <script>
        for (let n = 1; n <= 40; n++) {
            document.write(`<p style="margin: 0; padding: 4px 0"><button onclick="document.getElementById('clicked').textContent = 'clicked ${n}'">Button ${n}</button></p>`);
        }
    </script>
</div>
<p id="clicked"></p>"#;

#[test]
fn a_click_scrolls_its_element_into_view_inside_a_scrolled_container() {
    browse(html(SCROLL_BOX), async |app: Application| {
        app.visit("/")
            .await
            .click("Button 12")
            .assert_see_in("#clicked", "clicked 12")
            .assert_script("document.getElementById('box').scrollTop > 0", true)
            .await;
    });
}

#[test]
fn a_click_scrolls_its_element_out_from_under_a_fixed_bar() {
    browse(
        html(
            r#"<div style="height: 660px"></div>
            <button onclick="document.getElementById('clicked').textContent = 'clicked'">Under the bar</button>
            <p id="clicked"></p>
            <div style="height: 2000px"></div>
            <nav style="position: fixed; bottom: 0; left: 0; right: 0; height: 100px; background: #fff">Tabs</nav>"#,
        ),
        async |app: Application| {
            app.visit("/")
                .await
                .click("Under the bar")
                .assert_see_in("#clicked", "clicked")
                .await;
        },
    );
}

#[test]
fn a_click_reaches_a_link_that_wraps_across_lines() {
    browse(
        html(
            r#"<p style="width: 14rem; font: 16px/1.5 sans-serif">If the button doesn't work, <a href="/verified">open this
            link to verify your email address</a> instead.</p>"#,
        ),
        async |app: Application| {
            app.visit("/")
                .await
                // The center of the link's box falls between its lines, on the paragraph's text...
                .assert_script(
                    "(() => { const link = document.querySelector('a'); const box = link.getBoundingClientRect(); \
                     return link.getClientRects().length > 1 && document.elementFromPoint(box.x + box.width / 2, box.y + box.height / 2) !== link; })()",
                    true,
                )
                .click("open this link to verify your email address")
                .assert_path_is("/verified")
                .await;
        },
    );
}

#[test]
fn a_click_leaves_the_scroll_alone_when_its_element_is_reachable() {
    browse(html(SCROLL_BOX), async |app: Application| {
        let page = app.visit("/").await;
        page.script("document.getElementById('box').scrollTop = 30").await;

        page.click("Button 3")
            .assert_see_in("#clicked", "clicked 3")
            .assert_script("document.getElementById('box').scrollTop", 30)
            .await;
    });
}

#[test]
fn fill_sets_inputs_that_typing_cannot_fill() {
    browse(
        html(
            r#"<input name="birthday" type="date"><input name="alarm" type="time"><input name="meeting" type="datetime-local">
            <input name="shade" type="color"><input name="volume" type="range" min="0" max="10"><p id="changes"></p>
            <script>
                document.addEventListener('change', (event) => document.getElementById('changes').textContent += event.target.name + ' ');
            </script>"#,
        ),
        async |app: Application| {
            app.visit("/")
                .await
                .fill("birthday", "1990-05-17")
                .fill("alarm", "07:30")
                .fill("meeting", "2026-12-19T09:15")
                .fill("shade", "#ff0000")
                .fill("volume", "7")
                .assert_value("birthday", "1990-05-17")
                .assert_value("alarm", "07:30")
                .assert_value("meeting", "2026-12-19T09:15")
                .assert_value("shade", "#ff0000")
                .assert_value("volume", "7")
                .assert_see_in("#changes", "birthday alarm meeting shade volume")
                .await;
        },
    );
}

#[test]
#[should_panic(expected = "`1990-13-45` isn't a valid value for an input of the type `date`")]
fn filling_a_date_input_with_an_invalid_date_fails() {
    browse(
        html(r#"<input name="birthday" type="date">"#),
        async |app: Application| {
            app.visit("/").await.fill("birthday", "1990-13-45").await;
        },
    );
}

/// A field whose own `value` setter records what the page set, as React's does, so it reports
/// only a change that the setter didn't make.
const CONTROLLED: &str = r#"<input id="search" value="plants"><textarea id="notes">Water them</textarea><p id="seen"></p>
<script>
    for (const field of document.querySelectorAll('input, textarea')) {
        const native = Object.getOwnPropertyDescriptor(Object.getPrototypeOf(field), 'value');
        let tracked = field.value;
        Object.defineProperty(field, 'value', {
            get() { return native.get.call(this); },
            set(value) { tracked = String(value); native.set.call(this, value); },
        });
        field.addEventListener('input', () => {
            if (field.value === tracked) return;
            tracked = field.value;
            document.getElementById('seen').textContent += `${field.id}=[${field.value}] `;
        });
    }
</script>"#;

#[test]
fn clear_empties_a_controlled_field_so_its_page_sees_it() {
    browse(html(CONTROLLED), async |app: Application| {
        app.visit("/")
            .await
            .clear("search")
            .fill("notes", "")
            .assert_value("search", "")
            .assert_value("notes", "")
            .assert_see_in("#seen", "search=[] notes=[]")
            .await;
    });
}

#[test]
fn can_fill_an_input_with_exact_match_css_selectors() {
    browse(
        html(r#"<form><input type="text" name="username" id="username" value="Initial Value"></form>"#),
        async |app: Application| {
            let mut page = app.visit("/").await;
            for selector in [
                "[name]",
                r#"[name*="username"]"#,
                r#"[name^="username"]"#,
                r#"[name$="username"]"#,
                r#"input[name="username"]"#,
            ] {
                page = page.refresh().fill(selector, "New Username").await;
                assert_eq!(page.value("#username").await, "New Username", "with `{selector}`");
            }
        },
    );
}

#[test]
fn may_type_text_in_an_input_field_and_a_textarea() {
    browse(
        html(r#"<input id="name" name="name" type="text" value="Initial Value"><textarea id="message"></textarea>"#),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .type_text("#name", "John Doe")
                .type_text("#message", "Hello World")
                .await;
            assert_eq!(page.value("#name").await, "John Doe");
            assert_eq!(page.value("#message").await, "Hello World");
        },
    );
}

#[test]
fn may_type_text_slowly_after_what_the_field_holds() {
    browse(
        html(
            r#"<input id="name" name="name" type="text" value="Hi ">
            <script>window.keys = 0; document.getElementById("name").addEventListener("keydown", () => window.keys++);</script>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await;
            let started = Instant::now();
            let page = page.type_slowly("#name", "John Doe").await;
            let elapsed = started.elapsed();

            assert_eq!(page.value("#name").await, "Hi John Doe");
            assert_eq!(page.script("window.keys").await, json!(8));
            assert!(
                elapsed >= Duration::from_millis(700),
                "8 keys 100 ms apart took only {elapsed:?}"
            );
        },
    );
}

#[test]
fn type_slowly_types_non_ascii_characters_and_a_newline_into_a_textarea() {
    browse(
        html(
            r#"<textarea id="message">Hi </textarea>
            <script>window.enters = 0; document.getElementById("message").addEventListener("keydown", (e) => { if (e.key === "Enter") window.enters++; });</script>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.type_slowly("#message", "héllo\nwörld ✓").await;
            assert_eq!(page.value("#message").await, "Hi héllo\nwörld ✓");
            assert_eq!(page.script("window.enters").await, json!(1));
        },
    );
}

#[test]
fn a_selector_finds_an_id_before_a_name_and_a_name_before_text() {
    browse(
        html(
            r#"<input name="email" id="by-name"><input id="email"><label>phone</label><input name="phone">
            <button type="button" onclick="this.textContent = 'Save clicked'">Save draft</button>
            <button type="button" onclick="this.textContent = 'Clicked'">Save</button>"#,
        ),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .fill("email", "by id")
                .fill("phone", "by name")
                .click("Save")
                .await;
            assert_eq!(page.value("#email").await, "by id");
            assert_eq!(page.value("#by-name").await, "");
            assert_eq!(page.value("[name=phone]").await, "by name");
            page.assert_see("Save draft").assert_see("Clicked").await;
        },
    );
}

#[test]
fn an_at_selector_finds_data_test_and_data_testid() {
    browse(
        html(r#"<input data-test="first"><input data-testid="second">"#),
        async |app: Application| {
            let page = app.visit("/").await.fill("@first", "one").fill("@second", "two").await;
            assert_eq!(page.value("[data-test=first]").await, "one");
            assert_eq!(page.value("[data-testid=second]").await, "two");
        },
    );
}

#[test]
fn steps_wait_for_an_element_that_a_script_adds_late() {
    browse(
        html(
            r#"<div id="slot"></div>
            <script>
                setTimeout(() => {
                    document.getElementById("slot").innerHTML =
                        '<button type="button" onclick="document.getElementById(\'result\').textContent = \'Late clicked\'">Late button</button>'
                        + '<input name="late-field"><p id="late-text">Late text</p><div id="result"></div>';
                }, 800);
            </script>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await;
            let started = Instant::now();
            let page = page.click("Late button").assert_see_in("#result", "Late clicked").await;
            assert!(started.elapsed() >= Duration::from_millis(500), "the click didn't wait");

            let page = page.refresh().fill("late-field", "Filled late").await;
            assert_eq!(page.value("late-field").await, "Filled late");

            let page = page.refresh().assert_see("Late text").await;

            let page = page.refresh().await;
            assert_eq!(page.text("#late-text").await, "Late text");
        },
    );
}

#[test]
fn may_click_a_link() {
    browse(
        routes(|route| {
            route.get("/", || async { Html(r#"<a href="/about">About Us</a>"#) });
            route.get("/about", || async { Html("About Page") });
        }),
        async |app: Application| {
            app.visit("/")
                .await
                .assert_path_is("/")
                .click("About Us")
                .assert_path_is("/about")
                .assert_see("About Page")
                .await;
        },
    );
}

#[test]
fn may_click_a_javascript_link_that_takes_a_few_milliseconds_to_redirect() {
    browse(
        routes(|route| {
            route.get("/", || async {
                Html(
                    r#"<a href="/about" id="about-link">Really</a>
                    <button id="click-about">Click About</button>
                    <script>
                        document.getElementById("click-about").addEventListener("click", function () {
                            setTimeout(function () { document.getElementById("about-link").click(); }, 1);
                        });
                    </script>"#,
                )
            });
            route.get("/about", || async { Html("About Page") });
        }),
        async |app: Application| {
            app.visit("/")
                .await
                .click("Click About")
                .assert_path_is("/about")
                .assert_see("About Page")
                .await;
        },
    );
}

#[test]
fn may_click_a_link_with_an_id_selector() {
    browse(
        routes(|route| {
            route.get("/", || async {
                Html(r#"<a id="about-link" href="/about">About Us</a>"#)
            });
            route.get("/about", || async { Html("About Page") });
        }),
        async |app: Application| {
            app.visit("/").await.click("#about-link").assert_see("About Page").await;
        },
    );
}

#[test]
fn can_click_elements_via_exact_match_css_selectors() {
    browse(
        html(
            r#"<form>
                <button type="button" value="Click Me" name="test" onclick="document.getElementById('result').textContent = 'Button Clicked'">Click</button>
                <div id="result"></div>
            </form>"#,
        ),
        async |app: Application| {
            let mut page = app.visit("/").await;
            for selector in [
                "[name]",
                r#"[name*="test"]"#,
                r#"[name^="test"]"#,
                r#"[name$="test"]"#,
                r#"button[name="test"]"#,
            ] {
                page = page.refresh().click(selector).await;
                assert_eq!(page.text("#result").await, "Button Clicked", "with `{selector}`");
            }
        },
    );
}

#[test]
fn clicks_only_once_when_the_page_takes_longer_than_an_attempt_to_handle_the_click() {
    browse(
        html(
            r#"<button id="slow" type="button">Slow</button>
            <span id="clicks">0</span>
            <script>
                let clicks = 0;
                document.getElementById("slow").addEventListener("click", function () {
                    clicks += 1;
                    document.getElementById("clicks").textContent = String(clicks);
                    if (clicks === 1) {
                        const until = performance.now() + 1500;
                        while (performance.now() < until) {}
                    }
                });
            </script>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.click("#slow").await;
            assert_eq!(page.text("#clicks").await, "1");
        },
    );
}

#[test]
fn a_click_on_a_disabled_button_waits_and_fails() {
    browse(
        html(r#"<button type="button" disabled onclick="this.textContent = 'Clicked'">Save</button>"#),
        async |app: Application| {
            let page = app.visit("/").await;
            let (message, _) = crate::browser_support::failure(async move { drop(page.click("Save").await) }).await;
            assert!(
                message.contains(
                    "the browser step `click(\"Save\")` failed: the element matching `Save` isn't visible and enabled"
                ),
                "{message}"
            );
        },
    );
}

#[test]
fn can_right_click_an_element_by_id_and_by_text() {
    browse(
        html(
            r#"<div id="result"></div>
            <button id="test-button" oncontextmenu="document.getElementById('result').textContent = 'Right clicked'; return false;">Right Click Me</button>
            <div onclick="document.getElementById('result').textContent = 'Left clicked'" oncontextmenu="document.getElementById('result').textContent = 'Text right clicked'; return false;">Click me with right button</div>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.right_click("#test-button").await;
            assert_eq!(page.text("#result").await, "Right clicked");
            let page = page.right_click("Click me with right button").await;
            assert_eq!(page.text("#result").await, "Text right clicked");
        },
    );
}

#[test]
fn right_click_fires_contextmenu_with_the_right_button_and_not_click() {
    browse(
        html(
            r#"<button id="target" type="button">Target</button><p id="events"></p>
            <script>
                const target = document.getElementById("target");
                const log = (name) => (e) => { document.getElementById("events").textContent += `${name}:${e.button};`; };
                target.addEventListener("mousedown", log("mousedown"));
                target.addEventListener("click", log("click"));
                target.addEventListener("contextmenu", (e) => { e.preventDefault(); log("contextmenu")(e); });
            </script>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.right_click("#target").await;
            assert_eq!(page.text("#events").await, "mousedown:2;contextmenu:2;");
        },
    );
}

#[test]
fn right_click_scrolls_an_element_below_the_fold_into_view() {
    browse(
        html(
            r#"<div style="height: 3000px"></div>
            <div id="result"></div>
            <span id="far" oncontextmenu="document.getElementById('result').textContent = 'Far right clicked'; return false;">Far</span>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.right_click("#far").await;
            assert_eq!(page.text("#result").await, "Far right clicked");
        },
    );
}

#[test]
fn can_right_click_on_different_element_types() {
    browse(
        html(
            r##"<div id="result"></div>
            <button id="button" oncontextmenu="document.getElementById('result').textContent = 'button'; return false;">Button</button>
            <div id="div" oncontextmenu="document.getElementById('result').textContent = 'div'; return false;">Div</div>
            <span id="span" oncontextmenu="document.getElementById('result').textContent = 'span'; return false;">Span</span>
            <a href="#" id="link" oncontextmenu="document.getElementById('result').textContent = 'link'; return false;">Link</a>"##,
        ),
        async |app: Application| {
            let mut page = app.visit("/").await;
            for element in ["button", "div", "span", "link"] {
                page = page.right_click(&format!("#{element}")).await;
                assert_eq!(page.text("#result").await, element);
            }
        },
    );
}

#[test]
fn can_assert_a_context_menu_opens_on_right_click() {
    browse(
        html(
            r#"<div id="target" oncontextmenu="document.getElementById('context-menu').style.display = 'block'; return false;">Right click me</div>
            <div id="context-menu" role="menu" style="display: none; position: absolute; background: white; border: 1px solid black;">
                <div role="menuitem">Copy</div>
                <div role="menuitem">Paste</div>
                <div role="menuitem">Delete</div>
                <div role="menuitem">Properties</div>
            </div>"#,
        ),
        async |app: Application| {
            app.visit("/")
                .await
                .assert_missing("#context-menu")
                .assert_dont_see("Copy")
                .assert_dont_see("Properties")
                .right_click("#target")
                .assert_visible("#context-menu")
                .assert_see("Copy")
                .assert_see("Paste")
                .assert_see("Delete")
                .assert_see("Properties")
                .await;
        },
    );
}

#[test]
fn may_press_a_button_by_text_name_and_data_test() {
    browse(
        html(
            r#"<form>
                <button type="button" name="submit-btn" data-test="my-button" onclick="document.getElementById('result').textContent += 'pressed;'">Submit</button>
                <div id="result"></div>
            </form>"#,
        ),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .press("Submit")
                .press("submit-btn")
                .press("@my-button")
                .await;
            assert_eq!(page.text("#result").await, "pressed;pressed;pressed;");
        },
    );
}

#[test]
fn may_press_an_input_button_by_value_name_and_data_test() {
    browse(
        html(
            r#"<form>
                <input type="button" name="input-button" data-test="my-button" value="Click Me" onclick="document.getElementById('result').textContent += 'input;'">
                <div id="result"></div>
            </form>"#,
        ),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .press("Click Me")
                .press("input-button")
                .press("@my-button")
                .await;
            assert_eq!(page.text("#result").await, "input;input;input;");
        },
    );
}

#[test]
fn press_prefers_a_button_to_other_elements_with_the_same_text() {
    browse(
        html(
            r#"<h1 onclick="document.getElementById('result').textContent = 'heading'">Publish</h1>
            <button type="button" onclick="document.getElementById('result').textContent = 'button'">Publish</button>
            <div id="result"></div>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.press("Publish").await;
            assert_eq!(page.text("#result").await, "button");
        },
    );
}

#[test]
fn may_submit_a_form() {
    browse(
        html(
            r##"<form id="form" action="#"><button type="submit">Send</button></form>
            <span id="result">Not submitted</span>
            <script>
                document.getElementById("form").addEventListener("submit", function (event) {
                    event.preventDefault();
                    document.getElementById("result").textContent = "Submitted";
                });
            </script>"##,
        ),
        async |app: Application| {
            let page = app.visit("/").await.submit().await;
            assert_eq!(page.text("#result").await, "Submitted");
        },
    );
}

#[test]
fn submits_only_once_when_the_page_takes_longer_than_an_attempt_to_handle_the_submit() {
    browse(
        html(
            r##"<form id="form" action="#"><button type="submit">Send</button></form>
            <span id="submits">0</span>
            <script>
                let submits = 0;
                document.getElementById("form").addEventListener("submit", function (event) {
                    event.preventDefault();
                    submits += 1;
                    document.getElementById("submits").textContent = String(submits);
                    const until = performance.now() + 1500;
                    while (performance.now() < until) {}
                });
            </script>"##,
        ),
        async |app: Application| {
            let page = app.visit("/").await.submit().await;
            assert_eq!(page.text("#submits").await, "1");
        },
    );
}

#[test]
fn may_check_a_checkbox_whether_or_not_it_is_checked() {
    browse(
        html(
            r#"<input type="checkbox" id="terms" name="terms"><label for="terms">I agree to the terms</label>
            <input type="checkbox" id="news" name="news" checked>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.check("terms").check("news").await;
            assert_eq!(
                page.script("() => document.querySelector('input[name=terms]').checked")
                    .await,
                json!(true)
            );
            assert_eq!(
                page.script("() => document.querySelector('input[name=news]').checked")
                    .await,
                json!(true)
            );
        },
    );
}

#[test]
fn may_check_a_checkbox_with_a_specific_value() {
    browse(
        html(
            r#"<input type="checkbox" id="option1" name="options[]" value="1"><label for="option1">Option 1</label>
            <input type="checkbox" id="option2" name="options[]" value="2"><label for="option2">Option 2</label>"#,
        ),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .check(r#"input[name="options[]"][value="2"]"#)
                .await;
            assert_eq!(
                page.script("document.querySelector('#option2').checked").await,
                json!(true)
            );
            assert_eq!(
                page.script("document.querySelector('#option1').checked").await,
                json!(false)
            );
        },
    );
}

#[test]
fn may_uncheck_a_checkbox_whether_or_not_it_is_checked() {
    browse(
        html(r#"<input type="checkbox" id="terms" name="terms" checked><input type="checkbox" id="news" name="news">"#),
        async |app: Application| {
            let page = app.visit("/").await.uncheck("terms").uncheck("news").await;
            assert_eq!(
                page.script("document.querySelector('#terms').checked").await,
                json!(false)
            );
            assert_eq!(
                page.script("document.querySelector('#news').checked").await,
                json!(false)
            );
        },
    );
}

#[test]
fn may_uncheck_a_checkbox_with_a_specific_value() {
    browse(
        html(
            r#"<input type="checkbox" id="option1" name="options" value="1" checked>
            <input type="checkbox" id="option2" name="options" value="2" checked>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.uncheck("input[name=options][value='2']").await;
            assert_eq!(
                page.script("document.querySelector('#option1').checked").await,
                json!(true)
            );
            assert_eq!(
                page.script("document.querySelector('#option2').checked").await,
                json!(false)
            );
        },
    );
}

#[test]
fn may_select_a_radio_button_by_name_and_by_id() {
    browse(
        html(
            r#"<input type="radio" id="male" name="gender" value="male"><label for="male">Male</label>
            <input type="radio" id="female" name="gender" value="female"><label for="female">Female</label>
            <input type="radio" id="option1" name="option" value="1"><input type="radio" id="option2" name="option" value="2">"#,
        ),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .radio("gender", "female")
                .radio("#option2", "2")
                .await;
            assert_eq!(
                page.script("document.querySelector('#female').checked").await,
                json!(true)
            );
            assert_eq!(
                page.script("document.querySelector('#male').checked").await,
                json!(false)
            );
            assert_eq!(
                page.script("document.querySelector('#option2').checked").await,
                json!(true)
            );
            assert_eq!(
                page.script("document.querySelector('#option1').checked").await,
                json!(false)
            );
        },
    );
}

#[test]
fn may_select_an_option_by_value_or_label() {
    browse(
        html(
            r#"<select name="country" data-testid="my-country-field">
                <option value="us">United States</option>
                <option value="ca">Canada</option>
                <option value="mx">Mexico</option>
            </select>"#,
        ),
        async |app: Application| {
            app.visit("/")
                .await
                .assert_value("@my-country-field", "us")
                .select("country", "ca")
                .assert_value("country", "ca")
                .select("country", "Mexico")
                .assert_value("country", "mx")
                .await;
        },
    );
}

#[test]
fn may_select_multiple_options() {
    browse(
        html(
            r#"<select id="countries" name="countries[]" multiple>
                <option value="us">United States</option>
                <option value="ca">Canada</option>
                <option value="mx">Mexico</option>
            </select>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.select("countries", ["us", "Mexico"]).await;
            let selected = page
                .script(
                    "() => Array.from(document.querySelector('#countries').options).filter(option => option.selected).map(option => option.value)",
                )
                .await;
            assert_eq!(selected, json!(["us", "mx"]));
        },
    );
}

#[test]
fn may_select_options_that_look_like_options() {
    browse(
        html(
            r#"<select id="sizes" name="sizes[]" multiple>
                <option value="-v">Small</option>
                <option value="--headed">Medium</option>
                <option value="large">-- Large --</option>
            </select>"#,
        ),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .select("sizes", ["-v", "--headed", "-- Large --"])
                .await;
            let selected = page
                .script(
                    "() => Array.from(document.querySelector('#sizes').options).filter(option => option.selected).map(option => option.value)",
                )
                .await;
            assert_eq!(selected, json!(["-v", "--headed", "large"]));
        },
    );
}

#[test]
#[should_panic(expected = "the browser step `select(\"country\", [\"fr\"])` failed")]
fn may_not_select_an_option_that_does_not_exist() {
    browse(
        html(
            r#"<select name="country">
                <option value="us">United States</option>
                <option value="ca">Canada</option>
            </select>"#,
        ),
        async |app: Application| {
            app.visit("/").await.select("country", "fr").await;
        },
    );
}

#[test]
fn may_send_keys_to_an_element() {
    browse(
        html(
            r#"<input id="input" type="text">
            <script>
                document.getElementById("input").addEventListener("keydown", function (e) {
                    if (e.key === "Enter") this.value = "Enter pressed";
                });
            </script>"#,
        ),
        async |app: Application| {
            let page = app.visit("/").await.keys("#input", "Enter").await;
            assert_eq!(page.value("#input").await, "Enter pressed");
        },
    );
}

#[test]
fn may_send_multiple_keys_to_an_element() {
    browse(html(r#"<input id="input" type="text">"#), async |app: Application| {
        let page = app.visit("/").await.keys("#input", ["a", "b", "c"]).await;
        assert_eq!(page.value("input").await, "abc");
    });
}

#[test]
fn keys_wait_for_the_navigation_they_start() {
    browse(
        routes(|route| {
            route.get("/", || async {
                Html(r#"<form action="/search"><input name="q"></form>"#)
            });
            route.get("/search", || async { Html("<p>Results</p>") });
        }),
        async |app: Application| {
            let page = app.visit("/").await.fill("q", "rust").keys("q", "Enter").await;
            let url = page.script("location.pathname + location.search").await;
            assert_eq!(url, json!("/search?q=rust"));
        },
    );
}

#[test]
fn may_hover_an_element() {
    browse(
        html(
            r#"<style>
                #after { display: none; }
                #switch-text:hover #before { display: none; }
                #switch-text:hover #after { display: inline; }
            </style>
            <div id="switch-text"><span id="before">before</span><span id="after">after</span></div>"#,
        ),
        async |app: Application| {
            app.visit("/")
                .await
                .assert_see("before")
                .assert_dont_see("after")
                .hover("#switch-text")
                .assert_see("after")
                .assert_dont_see("before")
                .await;
        },
    );
}

const DRAG: &str = r#"<style>
        .box { width: 100px; height: 100px; padding: 10px; margin: 10px; display: inline-block; }
        #source { background-color: #f00; }
        #target { background-color: #0f0; }
    </style>
    <div class="box" id="source" name="source" draggable="true">Drag me</div>
    <div class="box" id="target" name="target">Drop here</div>
    <div id="result"></div>
    <script>
        const result = document.getElementById("result");
        document.getElementById("source").addEventListener("dragstart", (e) => e.dataTransfer.setData("text/plain", "dragged"));
        document.getElementById("target").addEventListener("dragover", (e) => e.preventDefault());
        document.getElementById("target").addEventListener("drop", (e) => {
            e.preventDefault();
            if (e.dataTransfer.getData("text/plain") === "dragged") result.textContent += "Element was dragged and dropped";
        });
    </script>"#;

#[test]
fn may_drag_an_element_to_another_element() {
    browse(html(DRAG), async |app: Application| {
        let page = app.visit("/").await.drag("#source", "#target").await;
        assert_eq!(page.text("#result").await, "Element was dragged and dropped");
    });
}

#[test]
fn may_drag_an_element_to_another_element_using_element_names() {
    browse(html(DRAG), async |app: Application| {
        let page = app.visit("/").await.drag("source", "target").await;
        assert_eq!(page.text("#result").await, "Element was dragged and dropped");
    });
}

/// A page with links to a file, one that names it with `download` and one whose response is an attachment, and a
/// button that counts its clicks.
fn downloads() -> Application {
    routes(|route| {
        route.get("/", || async {
            Html(
                r#"<a href="/orders.csv" download>Download CSV</a> <a href="/orders/export">Export everything</a>
                <button id="count" onclick="this.textContent = 'Clicked ' + (++this.dataset.clicks)" data-clicks="0">Count</button>"#,
            )
        });
        route.get("/orders.csv", || async { "id,total\n1,10\n" });
        route.get("/orders/export", || async {
            (
                [(
                    laravel::axum::http::header::CONTENT_DISPOSITION,
                    "attachment; filename=\"orders.csv\"",
                )],
                "id,total\n1,10\n",
            )
        });
    })
}

#[test]
fn a_click_on_a_download_link_does_not_wait_for_a_page() {
    browse(downloads(), async |app: Application| {
        let page = app.visit("/").await;
        let started = Instant::now();
        let page = page.click("Download CSV").click("#count").assert_see("Clicked 1").await;

        assert!(
            started.elapsed() < Duration::from_secs(3),
            "took {:?}",
            started.elapsed()
        );
        page.assert_path_is("/").await;
    });
}

#[test]
fn a_click_on_a_link_to_an_attachment_does_not_wait_for_a_page() {
    browse(downloads(), async |app: Application| {
        let page = app.visit("/").await;
        let started = Instant::now();
        let page = page
            .click("Export everything")
            .click("#count")
            .click("#count")
            .assert_see("Clicked 2")
            .await;

        assert!(
            started.elapsed() < Duration::from_secs(3),
            "took {:?}",
            started.elapsed()
        );
        page.assert_path_is("/").await;
    });
}

/// A page that opens a helper window, which says goodbye to it and closes itself at once or after a moment.
fn helper() -> Application {
    routes(|route| {
        route.get("/", || async {
            Html(
                r#"<button onclick="window.open('/helper', 'helper', 'popup')">Open the helper</button>
                <p id="said"></p>
                <script>let heard = 0; addEventListener('message', (event) => { document.getElementById('said').textContent = `${event.data} ${++heard}`; });</script>"#,
            )
        });
        route.get("/helper", || async {
            Html(
                r#"<button onclick="opener.postMessage('Bye', '*'); window.close()">Close now</button>
                <button onclick="opener.postMessage('Later', '*'); setTimeout(() => window.close(), 200)">Close soon</button>"#,
            )
        });
    })
}

#[test]
fn a_click_that_closes_its_window_returns_the_test_to_the_opener() {
    browse(helper(), async |app: Application| {
        let mut page = app.visit("/").await;
        for round in 1..=3 {
            page = page
                .click("Open the helper")
                .assert_path_is("/helper")
                .click("Close now")
                .assert_path_is("/")
                .assert_see_in("#said", &format!("Bye {round}"))
                .await;
        }
    });
}

#[test]
fn a_window_that_closes_while_a_script_runs_returns_the_test_to_the_opener() {
    browse(helper(), async |app: Application| {
        let page = app.visit("/").await.click("Open the helper").click("Close soon").await;
        let started = Instant::now();
        page.script("() => new Promise((resolve) => setTimeout(resolve, 500))")
            .await;
        page.assert_path_is("/").assert_see_in("#said", "Later 1").await;

        assert!(
            started.elapsed() < Duration::from_secs(3),
            "took {:?}",
            started.elapsed()
        );
    });
}

#[test]
fn may_attach_a_file_by_name_and_by_id() {
    browse(
        html(r#"<form><input type="file" id="avatar" name="avatar"><input type="file" id="cv" name="cv"></form>"#),
        async |app: Application| {
            let files = TempDir::with_files(
                "browser-attach",
                &[("avatar.txt", "test content"), ("cv.txt", "other content")],
            );
            let page = app
                .visit("/")
                .await
                .attach("avatar", files.join("avatar.txt"))
                .attach("#cv", files.join("cv.txt"))
                .await;
            let names = page
                .script("() => [document.querySelector('[name=avatar]').files[0].name, document.querySelector('#cv').files[0].size]")
                .await;
            assert_eq!(names, json!(["avatar.txt", 13]));
        },
    );
}

#[test]
fn attach_resolves_a_relative_path_against_the_base_path() {
    browse(
        html(r#"<input type="file" name="manifest">"#),
        async |app: Application| {
            let page = app.visit("/").await.attach("manifest", "Cargo.toml").await;
            let name = page
                .script("document.querySelector('[name=manifest]').files[0].name")
                .await;
            assert_eq!(name, json!("Cargo.toml"));
        },
    );
}

#[test]
fn may_attach_several_files_to_a_multiple_file_input() {
    browse(
        html(r#"<input type="file" name="photos[]" multiple>"#),
        async |app: Application| {
            let files = TempDir::with_files("browser-attach-files", &[("one.txt", "1"), ("two.txt", "22")]);
            let page = app
                .visit("/")
                .await
                .attach_files("photos[]", [files.join("one.txt"), files.join("two.txt")])
                .await;
            let names = page
                .script("[...document.querySelector('input').files].map((file) => file.name)")
                .await;
            assert_eq!(names, json!(["one.txt", "two.txt"]));
        },
    );
}

#[test]
#[should_panic(expected = "two.txt` doesn't exist")]
fn attaching_files_fails_when_one_is_missing() {
    browse(
        html(r#"<input type="file" name="photos" multiple>"#),
        async |app: Application| {
            let files = TempDir::with_files("browser-attach-missing", &[("one.txt", "1")]);
            app.visit("/")
                .await
                .attach_files("photos", [files.join("one.txt"), files.join("two.txt")])
                .await;
        },
    );
}

#[test]
fn attaching_a_missing_file_fails_at_once() {
    browse(
        html(r#"<input type="file" name="avatar">"#),
        async |app: Application| {
            let missing = std::env::temp_dir()
                .join("laravel-browser-tests-missing")
                .join("nothing.txt");
            let expected = format!("the file `{}` doesn't exist", missing.display());
            let page = app.visit("/").await;
            let (message, elapsed) =
                crate::browser_support::failure(async move { drop(page.attach("avatar", missing).await) }).await;
            assert!(message.contains(&expected), "{message}");
            assert!(message.contains("the browser step `attach(\"avatar\", "), "{message}");
            assert!(
                elapsed < Duration::from_secs(3),
                "the step took {elapsed:?}, not at once"
            );
        },
    );
}

#[test]
fn may_get_the_text_of_an_element_with_nested_elements() {
    browse(
        html(r#"<div id="content">Hello World</div><div id="nested">Hello <span>World</span></div>"#),
        async |app: Application| {
            let page = app.visit("/").await;
            assert_eq!(page.text("#content").await, "Hello World");
            assert_eq!(page.text("#nested").await, "Hello World");
        },
    );
}

#[test]
fn may_get_an_attribute_of_an_element_or_none() {
    browse(
        html(r#"<a id="link" href="/about" title="About Us">About</a>"#),
        async |app: Application| {
            let page = app.visit("/").await;
            assert_eq!(page.attribute("#link", "href").await.as_deref(), Some("/about"));
            assert_eq!(page.attribute("#link", "title").await.as_deref(), Some("About Us"));
            assert_eq!(page.attribute("#link", "rel").await, None);
        },
    );
}

#[test]
fn may_run_a_script_on_the_page() {
    browse(html(r#"<span id="value">Hello</span>"#), async |app: Application| {
        let page = app.visit("/").await;
        assert_eq!(
            page.script(r#"() => document.getElementById("value").textContent"#)
                .await,
            json!("Hello")
        );
        assert_eq!(page.script("return 40 + 2").await, json!(42));
        assert_eq!(page.script("Promise.resolve('awaited')").await, json!("awaited"));
    });
}

#[test]
fn runs_a_script_only_once_when_it_takes_longer_than_a_second() {
    browse(html("<script>window.runs = 0;</script>"), async |app: Application| {
        let page = app.visit("/").await;
        page.script(
            "() => {
                window.runs += 1;
                const until = performance.now() + 1500;
                while (performance.now() < until) {}
            }",
        )
        .await;
        assert_eq!(page.script("() => window.runs").await, json!(1));
    });
}

#[test]
#[should_panic(expected = "the browser step `assert_see(\"Hello\")` never ran: await the page")]
fn steps_that_are_never_awaited_panic_when_the_page_drops() {
    browse(html("<p>Hello</p>"), async |app: Application| {
        let page = app.visit("/").await;
        drop(page.assert_see("Hello"));
    });
}

#[test]
fn a_page_whose_steps_all_ran_drops_quietly() {
    browse(html("<p>Hello</p>"), async |app: Application| {
        let page = app.visit("/").await.assert_see("Hello").await;
        drop(page);
    });
}

#[test]
fn may_set_the_viewport_size() {
    browse(
        html(
            r#"<style>
                .mobile-only-element { display: none; }
                @media screen and (max-width: 600px) { .mobile-only-element { display: block; } }
            </style>
            <div class="mobile-only-element">Only visible on mobile</div>"#,
        ),
        async |app: Application| {
            let page = app
                .visit("/")
                .await
                .assert_dont_see("Only visible on mobile")
                .resize(600, 600)
                .assert_see("Only visible on mobile")
                .resize(800, 1200)
                .await;
            let size = page
                .script("() => ({ width: window.innerWidth, height: window.innerHeight })")
                .await;
            assert_eq!(size, json!({ "width": 800, "height": 1200 }));
        },
    );
}

const DIALOGS: &str = r#"
    <button onclick="out.textContent = String(confirm('Delete it?'))">Delete</button>
    <button onclick="out.textContent = String(prompt('Your name?', 'Guest'))">Rename</button>
    <button onclick="setTimeout(() => { out.textContent = String(confirm('Still there?')) }, 300)">Later</button>
    <button onclick="alert('Saved'); out.textContent = 'after the alert'">Save</button>
    <a href="/gone" onclick="return confirm('Leave the page?')">Leave</a>
    <p id="out">nothing</p>"#;

fn dialogs() -> Application {
    routes(|route| {
        route.get("/", || async { Html(DIALOGS) });
        route.get("/gone", || async { Html("<h1>Gone</h1>") });
    })
}

#[test]
fn may_accept_or_dismiss_a_confirm_dialog() {
    browse(dialogs(), async |app: Application| {
        app.visit("/")
            .await
            .press("Delete")
            .assert_dialog_opened("Delete it?")
            .accept_dialog()
            .assert_see_in("#out", "true")
            .press("Delete")
            .dismiss_dialog()
            .assert_see_in("#out", "false")
            .await;
    });
}

#[test]
fn may_type_in_a_prompt_or_keep_its_default() {
    browse(dialogs(), async |app: Application| {
        app.visit("/")
            .await
            .press("Rename")
            .assert_dialog_opened("Your name?")
            .type_in_dialog("Taylor")
            .accept_dialog()
            .assert_see_in("#out", "Taylor")
            // OK without typing returns the text the prompt started with, as for a person...
            .press("Rename")
            .accept_dialog()
            .assert_see_in("#out", "Guest")
            .press("Rename")
            .type_in_dialog("Abigail")
            .dismiss_dialog()
            .assert_see_in("#out", "null")
            // A dismissed prompt's text doesn't carry over to the next one...
            .press("Rename")
            .accept_dialog()
            .assert_see_in("#out", "Guest")
            .await;
    });
}

#[test]
fn waits_for_a_dialog_that_opens_later() {
    browse(dialogs(), async |app: Application| {
        app.visit("/")
            .await
            .press("Later")
            .assert_dialog_opened("Still there?")
            .accept_dialog()
            .assert_see_in("#out", "true")
            .await;
    });
}

#[test]
fn accepting_a_confirm_follows_the_link_it_guards() {
    browse(dialogs(), async |app: Application| {
        app.visit("/")
            .await
            .click("Leave")
            .dismiss_dialog()
            .assert_path_is("/")
            .click("Leave")
            .accept_dialog()
            .assert_path_is("/gone")
            .assert_see("Gone")
            .await;
    });
}

#[test]
fn an_alert_closes_by_itself() {
    browse(dialogs(), async |app: Application| {
        app.visit("/")
            .await
            .press("Save")
            .assert_see_in("#out", "after the alert")
            .await;
    });
}

#[test]
fn an_unanswered_dialog_fails_the_next_step_at_once() {
    browse(dialogs(), async |app: Application| {
        let page = app.visit("/").await;
        let (message, elapsed) =
            crate::browser_support::failure(
                async move { drop(page.press("Delete").assert_see_in("#out", "true").await) },
            )
            .await;

        assert!(
            message.starts_with(
                "the browser step `assert_see_in(\"#out\", \"true\")` failed: A JavaScript confirm dialog is blocking the page: \"Delete it?\". Answer it with `accept_dialog()` or `dismiss_dialog()`"
            ),
            "{message}"
        );
        assert!(elapsed < Duration::from_secs(4), "the step took {elapsed:?}");
    });
}

#[test]
fn a_dialog_with_another_message_fails_the_assertion() {
    browse(dialogs(), async |app: Application| {
        let page = app.visit("/").await.press("Delete").await;
        let (message, _) =
            crate::browser_support::failure(async move { drop(page.assert_dialog_opened("Delete everything?").await) })
                .await;

        assert!(
            message.contains(
                "expected a dialog that says `Delete everything?`, but the open confirm dialog says `Delete it?`"
            ),
            "{message}"
        );
    });
}

#[test]
fn answering_without_a_dialog_fails() {
    browse(dialogs(), async |app: Application| {
        let page = app.visit("/").await;
        let (message, _) = crate::browser_support::failure(async move { drop(page.accept_dialog().await) }).await;

        assert!(
            message.contains("expected a dialog to answer, but none is open"),
            "{message}"
        );
    });
}

const OPENER: &str = r#"
    <p>The opener</p>
    <a href="/other" target="_blank">Read more</a>
    <button onclick="helper = window.open('/other', 'helper', 'popup')">Open the helper</button>
    <button onclick="helper.close()">Close the helper</button>"#;

fn tabs() -> Application {
    routes(|route| {
        route.get("/", || async { Html(OPENER) });
        route.get("/other", || async { Html("<p>Another page</p>") });
    })
}

#[test]
fn may_switch_between_the_tabs_a_test_opened() {
    browse(tabs(), async |app: Application| {
        app.visit("/")
            .await
            .click("Read more")
            .assert_path_is("/other")
            .assert_tab_count(2)
            .switch_to_tab(0)
            .assert_path_is("/")
            .assert_see("The opener")
            .switch_to_tab(1)
            .assert_see("Another page")
            .await;
    });
}

#[test]
fn the_opener_may_close_a_window_the_test_left() {
    browse(tabs(), async |app: Application| {
        app.visit("/")
            .await
            .press("Open the helper")
            .assert_see("Another page")
            .switch_to_tab(0)
            .press("Close the helper")
            .assert_tab_count(1)
            .assert_see("The opener")
            .await;
    });
}

#[test]
fn switching_to_a_tab_that_isnt_open_fails() {
    browse(tabs(), async |app: Application| {
        let page = app.visit("/").await;
        let (message, _) = crate::browser_support::failure(async move { drop(page.switch_to_tab(1).await) }).await;

        assert!(
            message.contains("`switch_to_tab(1)` failed: expected a tab at index 1, but 1 tab is open"),
            "{message}"
        );
    });
}

// The frame sits below the fold, with a margin, border, and padding, so a click that misses where its content starts
// lands on the parent page...
const FRAMES: &str = r#"
    <div style="height: 900px">The parent page</div>
    <p id="log">No message.</p>
    <iframe id="widget" src="/widget" style="margin: 40px; border: 9px solid; padding: 13px; width: 500px; height: 220px"></iframe>
    <iframe id="inline" srcdoc="<p>Inline words</p><button onclick=&quot;this.textContent = 'Pressed'&quot;>Press me</button>"></iframe>
    <iframe id="sealed" sandbox srcdoc="<p>Sealed words</p>"></iframe>
    <script>addEventListener('message', (event) => { log.textContent = event.data; });</script>"#;

const WIDGET: &str = r#"
    <p>Inside the frame</p>
    <input name="note">
    <button onclick="sent.textContent = 'Sent ' + document.querySelector('[name=note]').value; parent.postMessage('Got ' + document.querySelector('[name=note]').value, '*')">Send</button>
    <p id="sent"></p>
    <div id="menu" oncontextmenu="event.preventDefault(); this.textContent = 'Menu opened'">Right-click me</div>
    <label><input type="checkbox" name="agree"> Agree</label>
    <span id="tip" onmouseover="this.textContent = 'Tip shown'">Hover me</span>"#;

fn frames() -> Application {
    routes(|route| {
        route.get("/", || async { Html(FRAMES) });
        // A policy without `unsafe-eval`, which forbids evaluating strings as scripts...
        route.get("/widget", || async {
            (
                [("content-security-policy", "script-src 'self' 'unsafe-inline'")],
                Html(WIDGET),
            )
        });
    })
}

#[test]
fn steps_within_a_frame_act_in_its_page() {
    browse(frames(), async |app: Application| {
        app.visit("/")
            .await
            .assert_dont_see("Inside the frame")
            .within_frame("#widget", |frame| {
                frame
                    .assert_see("Inside the frame")
                    .assert_dont_see("The parent page")
                    .fill("note", "hello")
                    .press("Send")
                    .assert_see_in("#sent", "Sent hello")
                    .right_click("#menu")
                    .assert_see("Menu opened")
                    .check("agree")
                    .assert_checked("agree")
                    .uncheck("agree")
                    .assert_not_checked("agree")
                    .hover("#tip")
                    .assert_see("Tip shown")
                    .assert_path_is("/widget")
                    .assert_script("document.querySelector('[name=note]').value", "hello")
            })
            .assert_see_in("#log", "Got hello")
            .assert_path_is("/")
            .navigate("/")
            // The page loads at its top, so the frame starts below the visible part...
            .within_frame("#inline", |frame| {
                frame.press("Press me").assert_see("Pressed").assert_see("Inline words")
            })
            .assert_dont_see("Inline words")
            .await;
    });
}

#[test]
fn a_frame_of_another_origin_is_out_of_reach() {
    browse(frames(), async |app: Application| {
        let page = app.visit("/").await;
        let (message, _) = crate::browser_support::failure(async move {
            drop(
                page.within_frame("#sealed", |frame| frame.assert_see("Sealed words"))
                    .await,
            )
        })
        .await;

        assert!(
            message.contains("`within_frame(\"#sealed\")` failed: the frame `#sealed` shows a page of another origin, or is sandboxed"),
            "{message}"
        );
    });
}

// `URL` alone is the document's URL inside an inline handler...
const DOWNLOADS: &str = r#"
    <a href="/orders.csv">Export</a>
    <a href="/notes.txt" download="renamed.txt">Save the notes</a>
    <form method="post" action="/report"><input name="title" value="Sales"><button>Build the report</button></form>
    <button onclick="const link = document.createElement('a'); link.href = window.URL.createObjectURL(new Blob(['made,here\n'])); link.download = 'made.csv'; link.click()">Make a file</button>
    <a href="/elsewhere">Go elsewhere</a>
    <p>Downloads</p>"#;

#[derive(serde::Deserialize, laravel::validation::Validate)]
#[validate(anyone)]
struct Report {
    title: String,
}

fn saved_files() -> Application {
    routes(|route| {
        route.get("/", || async { Html(DOWNLOADS) });
        route.get("/orders.csv", || async {
            (
                [(
                    laravel::axum::http::header::CONTENT_DISPOSITION,
                    "attachment; filename=\"orders.csv\"",
                )],
                "number,total\nA-1,9.50\n",
            )
        });
        route.get("/notes.txt", || async { "a note" });
        route.post(
            "/report",
            |laravel::validation::Valid(report): laravel::validation::Valid<Report>| async move {
                (
                    [(
                        laravel::axum::http::header::CONTENT_DISPOSITION,
                        "attachment; filename=\"report.txt\"",
                    )],
                    format!("Report: {}", report.title),
                )
            },
        );
        route.get("/elsewhere", || async { Html("<p>Elsewhere</p>") });
    })
}

#[test]
fn may_download_the_files_that_links_forms_and_scripts_save() {
    browse(saved_files(), async |app: Application| {
        let page = app.visit("/").await;

        let file = page.download("Export").await;
        assert_eq!(
            (file.name.as_str(), file.text().as_str()),
            ("orders.csv", "number,total\nA-1,9.50\n")
        );
        // A second download of the same name is its own file...
        assert_eq!(page.download("Export").await.name, "orders.csv");

        let file = page.download("Save the notes").await;
        assert_eq!((file.name.as_str(), file.text().as_str()), ("renamed.txt", "a note"));

        let page = page.fill("title", "Returns").await;
        let file = page.download("Build the report").await;
        assert_eq!(
            (file.name.as_str(), file.text().as_str()),
            ("report.txt", "Report: Returns")
        );

        let file = page.download("Make a file").await;
        assert_eq!(
            (file.name.as_str(), file.contents.as_slice()),
            ("made.csv", b"made,here\n".as_slice())
        );

        page.assert_path_is("/").assert_see("Downloads").await;
    });
}

#[test]
fn a_click_that_starts_no_download_fails() {
    browse(saved_files(), async |app: Application| {
        let page = app.visit("/").await;
        let (message, _) =
            crate::browser_support::failure(async move { drop(page.download("Go elsewhere").await) }).await;

        assert!(
            message.contains("`download(\"Go elsewhere\")` failed: expected a download to start, but none did"),
            "{message}"
        );
    });
}
