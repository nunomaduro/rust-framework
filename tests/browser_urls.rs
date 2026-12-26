use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use laravel::Application;
use laravel::axum::response::Html;
use laravel::cache;
use laravel::http::middleware::ValidateSignature;
use laravel::http::{Redirect, Request};
use laravel::prelude::*;
use laravel::queue::{Queueable, job};
use laravel::routing::Params;
use laravel::session::Session;
use laravel::testing::InteractsWithBrowser;
use rstest::rstest;

use crate::browser_support::{browse, configure, failure, routes};

async fn test_path() -> Html<&'static str> {
    Html("Test Path Page")
}

async fn test_slug(Params(slug): Params<String>) -> Html<String> {
    Html(format!("Test Path Page {slug}"))
}

fn pages() -> Application {
    routes(|route| {
        route.get("/test-url", || async { Html("Test URL Page") });
        route.get("/login", || async { Html("Login Page") });
        route.get("/test-path", test_path);
        route.get("/test-path/{slug}", test_slug);
        route.get("/test/nested/path", || async { Html("Test Nested Path Page") });
        route.get("/test-query", || async { Html("Test Query Page") });
        route.get("/test-fragment", || async {
            Html(r#"<div id="content">Test Fragment Page</div><script>window.location.hash = "section1-subsection";</script>"#)
        });
        route.get("/users/{id}/edit", || async { Html("Edit user") });
        route.get("/café/{dish}", || async { Html("Dish") });
    })
}

async fn origin(page: &laravel::testing::Page) -> String {
    page.script("location.origin").await
}

#[test]
fn assert_url_is_accepts_a_full_url_a_path_or_wildcards() {
    browse(pages(), async |app: Application| {
        let page = app.visit("/test-url?ignored=1#and-this").await;
        let origin = origin(&page).await;
        assert_eq!(origin, "http://localhost");
        page.assert_url_is(&format!("{origin}/test-url"))
            .assert_url_is("/test-url")
            .assert_url_is("*://*/test-url")
            .assert_url_is("http://localhost/test-*")
            .await;
    });
}

#[test]
#[should_panic(expected = "expected the path to be `/wrong-path`, but it's `/login`")]
fn asserting_the_path_of_a_url_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/login").assert_url_is("/wrong-path").await;
    });
}

#[test]
#[should_panic(expected = "expected the URL to be `*://*/wrong-path`, but it's `http://localhost/login`")]
fn asserting_a_wildcard_url_fails_when_it_does_not_match() {
    browse(pages(), async |app: Application| {
        app.visit("/login").assert_url_is("*://*/wrong-path").await;
    });
}

#[test]
fn asserting_a_full_url_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        let page = app.visit("/test-url").await;
        let expected = format!("{}/wrong-url", origin(&page).await);
        let (message, _) = failure(async move {
            page.assert_url_is(&expected).await;
        })
        .await;
        assert!(
            message.contains("/wrong-url`, but it's `http://localhost/"),
            "{message}"
        );
        assert!(message.contains("/test-url`"), "{message}");
    });
}

#[test]
fn url_returns_the_current_url_after_a_click() {
    browse(
        routes(|route| {
            route.get("/link", || async { Html(r#"<a href="/test-url">Test URL</a>"#) });
            route.get("/test-url", || async { Html("Test URL Page") });
        }),
        async |app: Application| {
            let page = app.visit("/link").await;
            page.click("Test URL").assert_path_is("/test-url").await;
            let origin = origin(&page).await;
            assert_eq!(page.url().await, format!("{origin}/test-url"));
        },
    );
}

#[test]
fn an_https_app_url_keeps_the_session() {
    let app = Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([("APP_URL", "https://example.com")])
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/visits", |session: Session| async move {
                    let visits = session.get::<u32>("visits").unwrap_or(0) + 1;
                    session.put("visits", visits);

                    format!("Visit {visits}")
                });
            });
        })
        .create();

    browse(app, async |app: Application| {
        app.visit("https://example.com/visits")
            .assert_url_is("https://example.com/visits")
            .assert_see("Visit 1")
            .navigate("https://example.com/visits")
            .assert_url_is("https://example.com/visits")
            .assert_see("Visit 2")
            .await;
    });
}

#[test]
fn scheme_host_and_port_assertions_check_the_current_url() {
    browse(pages(), async |app: Application| {
        app.visit("/test-url")
            .assert_scheme_is("http")
            .assert_scheme_is_not("https")
            .assert_host_is("localhost")
            .assert_host_is_not("wrong-host.com")
            .assert_port_is(80)
            .assert_port_is_not(9999)
            .await;
    });
}

#[test]
#[should_panic(expected = "expected the scheme to be `https`, but it's `http`")]
fn asserting_the_scheme_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/test-url").assert_scheme_is("https").await;
    });
}

#[test]
#[should_panic(expected = "expected the scheme not to be `http`, but it is")]
fn asserting_the_scheme_differs_fails_when_it_matches() {
    browse(pages(), async |app: Application| {
        app.visit("/test-url").assert_scheme_is_not("http").await;
    });
}

#[test]
#[should_panic(expected = "expected the host to be `wrong-host.com`, but it's `localhost`")]
fn asserting_the_host_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/test-url").assert_host_is("wrong-host.com").await;
    });
}

#[test]
#[should_panic(expected = "expected the host not to be `localhost`, but it is")]
fn asserting_the_host_differs_fails_when_it_matches() {
    browse(pages(), async |app: Application| {
        app.visit("/test-url").assert_host_is_not("localhost").await;
    });
}

#[test]
#[should_panic(expected = "expected the port to be `9999`, but it's `")]
fn asserting_the_port_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/test-url").assert_port_is(9999).await;
    });
}

#[test]
#[should_panic(expected = "expected the port not to be `80`, but it is")]
fn asserting_the_port_differs_fails_when_it_matches() {
    browse(pages(), async |app: Application| {
        app.visit("/test-url").assert_port_is_not(80).await;
    });
}

#[test]
fn path_assertions_check_the_whole_path_or_part_of_it() {
    browse(pages(), async |app: Application| {
        app.visit("/test/nested/path")
            .assert_path_is("/test/nested/path")
            .assert_path_is("/test/*/path")
            .assert_path_is_not("/wrong-path")
            .assert_path_begins_with("/test")
            .assert_path_ends_with("/path")
            .assert_path_contains("nested")
            .navigate(format!("/users/{}/edit", 42))
            .assert_path_is("/users/*/edit")
            .await;
    });
}

#[test]
fn may_assert_a_path_as_readable_text_or_percent_encoded() {
    browse(pages(), async |app: Application| {
        app.visit("/café/crème brûlée")
            .assert_path_is("/café/crème brûlée")
            .assert_path_is("/caf%C3%A9/cr%C3%A8me%20br%C3%BBl%C3%A9e")
            .assert_path_is("/café/*")
            .assert_path_is_not("/café/crème")
            .assert_path_begins_with("/café")
            .assert_path_ends_with("brûlée")
            .assert_path_contains("é/crème b")
            .assert_url_is("/café/crème brûlée")
            .assert_url_is("http://localhost/café/*")
            .navigate("/café/50%25")
            .assert_path_is("/café/50%25")
            .await;
    });
}

#[test]
#[should_panic(expected = "expected the path not to be `/café/menu`, but it is")]
fn may_fail_when_asserting_a_readable_path_is_not_but_it_is() {
    browse(pages(), async |app: Application| {
        app.visit("/café/menu").assert_path_is_not("/café/menu").await;
    });
}

#[test]
#[should_panic(expected = "expected the path to be `/café/menu`, but it's `/caf%C3%A9/tea`")]
fn may_fail_when_asserting_a_readable_path_but_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/café/tea").assert_path_is("/café/menu").await;
    });
}

#[test]
#[should_panic(expected = "expected the path to be `/wrong-path`, but it's `/test-path`")]
fn asserting_the_path_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/test-path").assert_path_is("/wrong-path").await;
    });
}

#[test]
#[should_panic(expected = "expected the path not to be `/test-path`, but it is")]
fn asserting_the_path_differs_fails_when_it_matches() {
    browse(pages(), async |app: Application| {
        app.visit("/test-path").assert_path_is_not("/test-path").await;
    });
}

#[test]
#[should_panic(expected = "expected the path to begin with `/wrong`, but it's `/test/nested/path`")]
fn asserting_the_start_of_the_path_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/test/nested/path").assert_path_begins_with("/wrong").await;
    });
}

#[test]
#[should_panic(expected = "expected the path to end with `/wrong`, but it's `/test/nested/path`")]
fn asserting_the_end_of_the_path_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/test/nested/path").assert_path_ends_with("/wrong").await;
    });
}

#[test]
#[should_panic(expected = "expected the path to contain `wrong`, but it's `/test/nested/path`")]
fn asserting_the_path_contains_text_fails_when_it_does_not() {
    browse(pages(), async |app: Application| {
        app.visit("/test/nested/path").assert_path_contains("wrong").await;
    });
}

#[test]
fn assert_route_matches_routes_with_or_without_parameters() {
    browse(pages(), async |app: Application| {
        app.visit("/test-path")
            .assert_route(test_path, ())
            .navigate("/test-path/example")
            .assert_route(test_slug, "example")
            .await;
    });
}

#[test]
#[should_panic(
    expected = "the browser step `assert_route(\"/test-path\")` failed: expected the path to be `/test-path`, but it's `/login`"
)]
fn asserting_a_route_fails_when_the_path_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/login").assert_route(test_path, ()).await;
    });
}

#[test]
#[should_panic(expected = "expected the path to be `/test-path/example`, but it's `/test-path/wrong-slug`")]
fn asserting_a_route_fails_when_its_parameters_differ() {
    browse(pages(), async |app: Application| {
        app.visit("/test-path/wrong-slug")
            .assert_route(test_slug, "example")
            .await;
    });
}

#[test]
fn query_string_assertions_check_parameters_and_their_values() {
    browse(pages(), async |app: Application| {
        app.visit("/test-query?param=value&empty=")
            .assert_query_string_present("param")
            .assert_query_string_has("param", "value")
            .assert_query_string_has("empty", "")
            .assert_query_string_missing("missing")
            .navigate("/test-query?tag=first&page=2&tag=last")
            .assert_query_string_has("tag", "first")
            .assert_query_string_has("tag", "last")
            .await;
    });
}

#[test]
#[should_panic(expected = "expected the query string to have `missing`, but the URL is `http://localhost/")]
fn asserting_a_query_string_parameter_is_present_fails_when_it_is_not() {
    browse(pages(), async |app: Application| {
        app.visit("/test-query?param=value")
            .assert_query_string_present("missing")
            .await;
    });
}

#[test]
#[should_panic(expected = "expected the query string's `param` to be `wrong`, but it's `value`")]
fn asserting_a_query_string_value_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/test-query?param=value")
            .assert_query_string_has("param", "wrong")
            .await;
    });
}

#[test]
#[should_panic(expected = "expected the query string's `tag` to be `2`, but it's `first`, `last`")]
fn may_fail_when_asserting_a_repeated_query_string_value_but_none_matches() {
    browse(pages(), async |app: Application| {
        app.visit("/test-query?tag=first&page=2&tag=last")
            .assert_query_string_has("tag", "2")
            .await;
    });
}

#[test]
#[should_panic(expected = "expected the query string not to have `param`, but the URL is `http://localhost/")]
fn asserting_a_query_string_parameter_is_missing_fails_when_it_is_not() {
    browse(pages(), async |app: Application| {
        app.visit("/test-query?param=value")
            .assert_query_string_missing("param")
            .await;
    });
}

#[test]
fn fragment_assertions_check_the_whole_fragment_or_its_start() {
    browse(pages(), async |app: Application| {
        app.visit("/test-fragment")
            .assert_fragment_is("section1-subsection")
            .assert_fragment_is("section1-*")
            .assert_fragment_begins_with("section1")
            .assert_fragment_is_not("wrong-section")
            .await;
    });
}

#[test]
#[should_panic(expected = "expected the fragment to be `wrong-section`, but it's `section1-subsection`")]
fn asserting_the_fragment_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/test-fragment").assert_fragment_is("wrong-section").await;
    });
}

#[test]
#[should_panic(expected = "expected the fragment to begin with `wrong`, but it's `section1-subsection`")]
fn asserting_the_start_of_the_fragment_fails_when_it_differs() {
    browse(pages(), async |app: Application| {
        app.visit("/test-fragment").assert_fragment_begins_with("wrong").await;
    });
}

#[test]
#[should_panic(expected = "expected the fragment not to be `section1-subsection`, but it is")]
fn asserting_the_fragment_differs_fails_when_it_matches() {
    browse(pages(), async |app: Application| {
        app.visit("/test-fragment")
            .assert_fragment_is_not("section1-subsection")
            .await;
    });
}

#[test]
fn back_and_forward_move_through_the_visited_pages() {
    browse(
        routes(|route| {
            route.get("/page-a", || async { Html("page 1") });
            route.get("/page-b", || async { Html("page 2") });
        }),
        async |app: Application| {
            app.visit("/page-a")
                .assert_see("page 1")
                .navigate("/page-b")
                .assert_see("page 2")
                .back()
                .assert_see("page 1")
                .assert_path_is("/page-a")
                .forward()
                .assert_see("page 2")
                .assert_path_is("/page-b")
                .await;
        },
    );
}

#[test]
fn back_and_forward_work_across_origins() {
    browse(
        routes(|route| {
            route.get("/page-a", || async { Html("page 1") });
        }),
        async |app: Application| {
            app.visit("/page-a")
                .navigate("data:text/html,<title>Away</title><h1>Elsewhere</h1>")
                .assert_title("Away")
                .back()
                .assert_see("page 1")
                .assert_path_is("/page-a")
                .forward()
                .assert_title("Away")
                .back()
                .assert_path_is("/page-a")
                .await;
        },
    );
}

#[test]
fn back_and_forward_stay_on_the_first_and_last_pages() {
    browse(
        routes(|route| {
            route.get("/page-a", || async { Html("page 1") });
        }),
        async |app: Application| {
            let page = app.visit("/page-a").await;
            let started = std::time::Instant::now();
            page.back()
                .assert_path_is("/page-a")
                .forward()
                .assert_path_is("/page-a")
                .await;
            assert!(started.elapsed().as_secs_f64() < 2.0, "took {:?}", started.elapsed());

            page.navigate("data:text/html,<title>Away</title>")
                .back()
                .assert_path_is("/page-a")
                .back()
                .assert_path_is("/page-a")
                .assert_see("page 1")
                .forward()
                .assert_title("Away")
                .await;
        },
    );
}

#[test]
fn forward_stays_on_the_last_page_after_a_page_of_another_origin() {
    browse(
        routes(|route| {
            route.get("/page-a", || async { Html("page 1") });
        }),
        async |app: Application| {
            let page = app
                .visit("/page-a")
                .navigate("data:text/html,<title>Away</title>")
                .await;
            let started = std::time::Instant::now();
            page.forward().assert_title("Away").await;

            assert!(started.elapsed().as_secs_f64() < 2.0, "took {:?}", started.elapsed());
        },
    );
}

#[test]
fn goes_back_and_forward_as_soon_as_the_page_is_ready() {
    browse(
        routes(|route| {
            route.get("/page-a", || async {
                Html(r#"<a href="/page-b">Next</a><button onclick="this.textContent = 'Clicked'">Click</button>"#)
            });
            route.get("/page-b", || async { Html("page 2") });
        }),
        async |app: Application| {
            let page = app.visit("/page-a").await;
            page.click("Next").assert_see("page 2").await;

            // The page that `back` restores from the back-forward cache isn't still navigating...
            let started = std::time::Instant::now();
            page.back()
                .click("Click")
                .assert_see("Clicked")
                .forward()
                .assert_path_is("/page-b")
                .await;
            let elapsed = started.elapsed();
            assert!(
                elapsed.as_secs_f64() < 2.0,
                "back, a click and forward took {elapsed:?}"
            );
        },
    );
}

#[test]
fn a_page_may_name_its_variables_after_browser_globals() {
    let scripts = [
        "const navigation = document.querySelector('a')",
        "const history = []",
        "const CSS = {}, innerWidth = 0, getComputedStyle = null, setTimeout = null, addEventListener = null;
        class Node {} class Element {} class Text {} class Event {} class Map {} class Set {}",
        // Unlike `const` and `class`, these replace the globals on `window`...
        "var navigation = document.querySelector('a'); var history = []; var Event = {}; var Promise = {};
        function Map() {} function Node(value) { this.value = value; }",
        "window.setTimeout = window.requestAnimationFrame = () => 0; window.Date = class { static now() { return 0; } };",
    ];
    for script in scripts {
        let app = routes(move |route| {
            route.get("/", || async { Html("<p>Home</p>") });
            route.get("/next", move || async move {
                Html(format!(
                    r##"<a href="#more">More</a> <button onclick="this.textContent = 'Clicked'">Click</button>
                    <script>{script}</script>"##
                ))
            });
        });
        browse(app, async |app: Application| {
            app.visit("/")
                .navigate("/next")
                .assert_see("More")
                .press("Click")
                .assert_see("Clicked")
                .click("More")
                .assert_fragment_is("more")
                .back()
                .assert_script("location.hash", "")
                .back()
                .assert_path_is("/")
                .assert_see("Home")
                .forward()
                .assert_path_is("/next")
                .await;
        });
    }
}

#[test]
fn a_history_move_that_never_happens_fails() {
    browse(
        routes(|route| {
            route.get("/", || async { Html("<p>Home</p>") });
            route.get("/stuck", || async {
                Html("<script>History.prototype.go = () => {}</script>")
            });
        }),
        async |app: Application| {
            let page = app.visit("/").navigate("/stuck").await;
            let (message, _) = failure(page.back()).await;
            assert!(
                message.contains("`back()` failed: the browser didn't move through its history"),
                "{message}"
            );
        },
    );
}

#[test]
fn a_page_may_keep_the_user_from_going_back() {
    const WARN: &str = "document.getElementById('warning').textContent = 'Unsaved changes'";

    browse(
        routes(|route| {
            route.get("/undo", || async {
                Html(format!(
                    r#"<p id="warning"></p><script>
                        history.pushState(1, '', '/undo?edit');
                        addEventListener('popstate', () => {{ if (history.state !== 1) {{ history.go(1); {WARN} }} }});
                    </script>"#
                ))
            });
            route.get("/cancel", || async {
                Html(format!(
                    r#"<p id="warning"></p><script>
                        history.pushState(1, '', '/cancel?edit');
                        navigation.addEventListener('navigate', (event) => {{
                            if (event.navigationType === 'traverse') {{ event.preventDefault(); {WARN} }}
                        }});
                    </script>"#
                ))
            });
            route.get("/ask", || async {
                Html(
                    r#"<p id="warning"></p><script>
                        history.pushState(1, '', '/ask?edit');
                        addEventListener('popstate', () => {
                            document.getElementById('warning').textContent = confirm('Leave?') ? 'Left' : 'Stayed';
                        });
                    </script>"#,
                )
            });
        }),
        async |app: Application| {
            for path in ["/undo", "/cancel"] {
                let page = app.visit(path).assert_query_string_present("edit").await;
                let started = std::time::Instant::now();
                page.back()
                    .assert_see("Unsaved changes")
                    .assert_query_string_present("edit")
                    .await;
                assert!(
                    started.elapsed().as_secs_f64() < 2.0,
                    "{path} took {:?}",
                    started.elapsed()
                );
            }

            app.visit("/ask")
                .back()
                .assert_dialog_opened("Leave?")
                .accept_dialog()
                .assert_see("Left")
                .await;
        },
    );
}

#[test]
fn refresh_loads_the_page_again() {
    let loads = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&loads);
    browse(
        routes(move |route| {
            route.get("/page", move || {
                let loads = Arc::clone(&counted);
                async move { Html(format!("<h1>Page {}</h1>", loads.fetch_add(1, Ordering::SeqCst) + 1)) }
            });
        }),
        async |app: Application| {
            app.visit("/page")
                .assert_see("Page 1")
                .refresh()
                .assert_see("Page 2")
                .await;
        },
    );
    assert_eq!(loads.load(Ordering::SeqCst), 2);
}

fn slow_pages(loads: &Arc<[AtomicUsize; 3]>) -> Application {
    let loads = Arc::clone(loads);
    routes(move |route| {
        for (index, path) in ["/page-a", "/page-b", "/page-c"].into_iter().enumerate() {
            let loads = Arc::clone(&loads);
            route.get(path, move || {
                let loads = Arc::clone(&loads);
                async move {
                    let load = loads[index].fetch_add(1, Ordering::SeqCst) + 1;
                    if load > 1 || index == 1 {
                        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
                    }
                    (
                        [("cache-control", "no-store")],
                        Html(format!(r#"<p id="page">{path} {load}</p>"#)),
                    )
                }
            });
        }
    })
}

#[test]
fn navigates_and_refreshes_only_once_when_the_page_is_slow() {
    let loads = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)]);
    let counted = Arc::clone(&loads);
    browse(slow_pages(&loads), async move |app: Application| {
        let page = app.visit("/page-a").await;
        page.navigate("/page-b").await;
        assert_eq!(page.text("#page").await, "/page-b 1");
        assert_eq!(counted[1].load(Ordering::SeqCst), 1);

        page.refresh().await;
        assert_eq!(page.text("#page").await, "/page-b 2");
        assert_eq!(counted[1].load(Ordering::SeqCst), 2);
    });
}

#[test]
fn goes_back_and_forward_only_once_when_the_page_is_slow() {
    let loads = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0)]);
    let counted = Arc::clone(&loads);
    browse(slow_pages(&loads), async move |app: Application| {
        let page = app.visit("/page-a").await;
        page.navigate("/page-b").navigate("/page-c").back().await;
        assert_eq!(page.text("#page").await, "/page-b 2");
        page.back().await;
        assert_eq!(page.text("#page").await, "/page-a 2");
        page.forward().await;
        assert_eq!(page.text("#page").await, "/page-b 3");
        let loads: Vec<usize> = counted.iter().map(|load| load.load(Ordering::SeqCst)).collect();
        assert_eq!(loads, [2, 3, 1]);
        assert_eq!(page.script::<String>("location.pathname").await, "/page-b");
    });
}

#[test]
fn assert_url_is_accepts_the_home_page_with_or_without_its_slash() {
    browse(
        routes(|route| {
            route.get("/", || async { Html("Home") });
            route.get("/about", || async { Html("About") });
        }),
        async |app: Application| {
            let page = app.visit("/").await;
            let home = page.url().await;
            page.assert_url_is(&home)
                .assert_url_is(home.trim_end_matches('/'))
                .assert_url_is("http://localhost/")
                .navigate("/about")
                .await;

            let (message, _) = failure(page.assert_url_is("http://localhost/")).await;
            assert!(
                message.contains("expected the URL to be `http://localhost/`"),
                "{message}"
            );
        },
    );
}

#[test]
fn a_page_may_register_a_service_worker_that_answers_its_requests() {
    const WORKER: &str = "
        addEventListener('install', () => skipWaiting());
        addEventListener('activate', (event) => event.waitUntil(clients.claim()));
        addEventListener('fetch', (event) => {
            if (new URL(event.request.url).pathname !== '/offline') return;
            event.respondWith(new Response('<h1>You are offline</h1>', { headers: { 'content-type': 'text/html' } }));
        });
    ";

    browse(
        routes(|route| {
            route.get("/", || async {
                Html(
                    "<p>Starting</p><script>
                        navigator.serviceWorker.oncontrollerchange = () => { document.querySelector('p').textContent = 'Ready'; };
                        navigator.serviceWorker.register('/sw.js');
                    </script>",
                )
            });
            route.get("/sw.js", || async { ([("content-type", "text/javascript")], WORKER) });
        }),
        async |app: Application| {
            // A worker belongs to its visit, so the second one registers another...
            for _ in 0..2 {
                let page = app.visit("/").assert_see("Ready").await;
                page.navigate("/offline").assert_see("You are offline").await;
            }
        },
    );
}

#[test]
fn a_page_may_start_dedicated_and_shared_workers() {
    browse(
        routes(|route| {
            route.get("/", || async {
                Html(
                    "<p id='dedicated'></p><p id='shared'></p><script>
                        new Worker('/worker.js').onmessage = (event) => { document.getElementById('dedicated').textContent = event.data; };
                        new SharedWorker('/shared.js').port.onmessage = (event) => { document.getElementById('shared').textContent = event.data; };
                    </script>",
                )
            });
            route.get("/worker.js", || async {
                (
                    [("content-type", "text/javascript")],
                    "postMessage('Hello from a worker')",
                )
            });
            route.get("/shared.js", || async {
                (
                    [("content-type", "text/javascript")],
                    "let pages = 0; onconnect = (event) => event.ports[0].postMessage(`Shared by ${++pages}`)",
                )
            });
        }),
        async |app: Application| {
            let first = app
                .visit("/")
                .assert_see("Hello from a worker")
                .assert_see("Shared by 1")
                .await;
            app.visit("/").assert_see("Shared by 1").await;

            // Chrome can lose the workers of a tab that has an opener: https://issues.chromium.org/issues/582409894...
            first
                .execute("void window.open('/', '_blank', 'noopener')")
                .assert_tab_count(2)
                .assert_see("Shared by 2")
                .await;
        },
    );
}

fn tenants(app_url: &'static str, tenant_domain: &'static str, session_domain: Option<&'static str>) -> Application {
    configure()
        .with_envs([("APP_URL", app_url)])
        .with_envs(session_domain.map(|domain| ("SESSION_DOMAIN", domain)))
        .with_routing(move |routing, _| {
            routing.web(move |route| {
                route.domain(tenant_domain).group(|route| {
                    route.get("/", tenant_home);
                    route.get("/leave", || async { Redirect::route(main_site, ()) });
                });
                route.get("/", main_site);
                route.get("/enter/{account}", |Params(account): Params<String>| async move {
                    Redirect::route(tenant_home, account)
                });
            });
        })
        .create()
}

async fn tenant_home(
    Params(account): Params<String>,
    session: Session,
    request: Request,
) -> laravel::Result<Html<String>> {
    Ok(Html(format!(
        r#"<h1>Tenant {account}</h1>{} <a href="{}">Beta</a> <a href="/leave">Leave</a>"#,
        greeting(&request, &session),
        laravel::url::route(tenant_home, "beta")?
    )))
}

async fn main_site(session: Session, request: Request) -> Html<String> {
    Html(format!("<h1>Main site</h1>{}", greeting(&request, &session)))
}

fn greeting(request: &Request, session: &Session) -> String {
    let visits = session.get::<u32>("visits").unwrap_or(0) + 1;
    session.put("visits", visits);

    format!(
        "<p>Page {visits} of this session.</p><p>Theme: {}.</p>",
        request.cookie("theme").unwrap_or_default()
    )
}

#[test]
fn urls_on_the_applications_domains_reach_the_tests_server_with_their_host() {
    // The test's Chrome serves each of these in turn...
    for (app_url, domain, main, acme, acme_url) in [
        (
            "http://app.localhost",
            "{account}.app.localhost",
            "app.localhost",
            "acme.app.localhost",
            "http://acme.app.localhost",
        ),
        (
            "https://example.com",
            "{account}.example.com",
            "example.com",
            "acme.example.com",
            "https://acme.example.com",
        ),
        (
            "http://localhost:8000",
            "{account}.tenants.test",
            "localhost",
            "acme.tenants.test",
            "http://acme.tenants.test:8000",
        ),
    ] {
        browse(tenants(app_url, domain, None), async |app: Application| {
            let page = app
                .visit(acme_url)
                .assert_see("Tenant acme")
                .assert_host_is(acme)
                .assert_see("Page 1 of this session")
                .refresh()
                .assert_see("Page 2 of this session")
                .click("Beta")
                .assert_see("Tenant beta")
                .assert_host_is(&acme.replace("acme", "beta"))
                .assert_see("Page 1 of this session")
                .back()
                .assert_see("Tenant acme")
                .await;

            page.navigate(app_url)
                .assert_see("Main site")
                .assert_host_is(main)
                .navigate("/enter/acme")
                .assert_see("Tenant acme")
                .assert_host_is(acme)
                .navigate("/")
                .assert_host_is(main)
                .await;
        });
    }
}

#[test]
fn a_subdomain_without_a_route_of_its_own_reaches_the_tests_server() {
    let app = configure()
        .with_envs([("APP_URL", "https://example.com")])
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get(
                    "/",
                    |request: Request| async move { format!("Host {}", request.host()) },
                );
            });
        })
        .create();
    browse(app, async |app: Application| {
        app.visit("https://a.b.example.com/")
            .assert_host_is("a.b.example.com")
            .assert_see("Host a.b.example.com")
            .navigate("https://example.com/")
            .assert_host_is("example.com")
            .await;
    });
}

#[test]
fn urls_of_other_sites_open_unchanged() {
    let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = elsewhere.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for stream in elsewhere.incoming() {
            use std::io::{Read as _, Write as _};
            let mut stream = stream.unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/html\r\ncontent-length: 16\r\nconnection: close\r\n\r\n<h1>Another</h1>");
        }
    });

    browse(
        tenants("http://app.localhost", "{account}.app.localhost", None),
        async |app: Application| {
            // A subdomain on another port is another site, such as a mail catcher...
            for host in ["127.0.0.1", "mail.app.localhost"] {
                app.visit(format!("http://{host}:{port}/"))
                    .assert_see("Another")
                    .assert_port_is(port)
                    .await;
            }
            // The names only look like the application's...
            for url in ["http://evilapp.localhost:1/", "http://app.localhost.invalid/"] {
                let (message, _) = failure(app.visit(url)).await;
                assert!(
                    message.contains("the page couldn't open: net::ERR_"),
                    "{url}: {message}"
                );
            }
        },
    );
}

#[test]
fn a_session_domain_shares_the_session_between_hosts() {
    let app = tenants("https://example.com", "{account}.example.com", Some(".example.com"));
    browse(app, async |app: Application| {
        app.visit("/")
            .assert_host_is("example.com")
            .assert_see("Page 1 of this session")
            .navigate("/enter/acme")
            .assert_see("Tenant acme")
            .assert_see("Page 2 of this session")
            .click("Leave")
            .assert_see("Page 3 of this session")
            .await;
    });
}

#[test]
fn a_cookie_belongs_to_the_host_of_the_visit() {
    let acme = "http://acme.app.localhost/";
    let app = tenants("http://app.localhost", "{account}.app.localhost", None);
    browse(app, async |app: Application| {
        app.visit(acme)
            .cookie("theme", "dark")
            .assert_see("Theme: dark.")
            .click("Beta")
            .assert_see("Theme: .")
            .await;
    });

    let app = tenants("http://app.localhost", "{account}.app.localhost", Some("app.localhost"));
    browse(app, async |app: Application| {
        app.visit(acme)
            .cookie("theme", "dark")
            .assert_see("Theme: dark.")
            .click("Beta")
            .assert_see("Theme: dark.")
            .click("Leave")
            .assert_see("Theme: dark.")
            .await;
    });
}

#[derive(Queueable)]
struct SendInvitation;

#[job]
impl SendInvitation {
    async fn handle(self) -> laravel::Result<()> {
        cache::put("invitation", laravel::url::to("/invitation"), 1.hours()).await?;

        Ok(())
    }
}

async fn send_invitation() -> laravel::Result<Html<String>> {
    SendInvitation.dispatch().await?;
    let url = cache::get::<String>("invitation").await?.unwrap_or_default();

    Ok(Html(format!(r#"<a href="{url}">Open the invitation</a>"#)))
}

async fn signed_invitation() -> &'static str {
    "You're invited"
}

fn invitations(app_url: &'static str) -> Application {
    configure()
        .with_env("APP_URL", app_url)
        .with_routing(move |routing, _| {
            routing.web(move |route| {
                route.get("/", move || async move {
                    Html(format!(
                        "<body><script>fetch('{app_url}/invitation').then(async (r) => document.body.append(await r.text()))</script>"
                    ))
                });
                route.get("/invitation", || async { "You're invited" });
                route.get("/redirect", move || async move { Redirect::to(format!("{app_url}/invitation")) });
                route.get("/send", send_invitation);
                route.get("/signed", signed_invitation).middleware(ValidateSignature);
            });
        })
        .create()
}

#[rstest]
#[case("http://localhost:8000", "localhost", 80)]
#[case("https://shop.test:8000", "shop.test", 443)]
#[case("http://[::1]:8000", "[::1]", 80)]
fn only_an_omitted_port_inherits_the_app_port(#[case] app_url: &'static str, #[case] host: &str, #[case] port: u16) {
    browse(invitations(app_url), async |app: Application| {
        app.visit(format!("{host}/invitation?next=:{port}"))
            .assert_port_is(8000)
            .navigate(format!("{host}:{port}/invitation"))
            .assert_port_is(port)
            .assert_see("You're invited")
            .await;
    });
}

#[rstest]
#[case("http://localhost:8000")]
#[case("http://127.0.0.1:8000")]
#[case("http://[::1]:8000")]
#[case("https://shop.test")]
fn a_fixed_url_in_the_javascript_reaches_the_application(#[case] app_url: &'static str) {
    browse(invitations(app_url), async |app: Application| {
        app.visit("/").assert_see("You're invited").await;
    });
}

#[rstest]
#[case("http://localhost:8000")]
#[case("https://shop.test")]
fn urls_on_the_app_url_stay_in_the_test(#[case] app_url: &'static str) {
    browse(invitations(app_url), async |app: Application| {
        app.visit("/redirect")
            .assert_url_is(&laravel::url::to("/invitation"))
            .assert_see("You're invited")
            .navigate("/send")
            .click("Open the invitation")
            .assert_url_is(&laravel::url::to("/invitation"))
            .assert_see("You're invited")
            .await;
    });
}

#[rstest]
#[case("http://localhost:8000")]
#[case("https://shop.test")]
fn a_signed_url_built_in_the_test_is_valid(#[case] app_url: &'static str) {
    browse(invitations(app_url), async |app: Application| {
        let url = laravel::url::signed_route(signed_invitation, ()).unwrap();
        app.visit(url).assert_see("You're invited").await;
    });
}
