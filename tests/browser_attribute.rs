use laravel::Application;
use laravel::axum::response::Html;

use crate::browser_support::configure;

fn application() -> Application {
    configure()
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", || async { Html("<p>Hello</p>") });
            });
        })
        .create()
}

#[laravel::test(app = crate::browser_attribute::application)]
#[should_panic(expected = "the browser step `assert_see(\"Hello\")` never ran: await the page")]
async fn a_page_dropped_with_steps_that_never_ran_fails_the_test(app: Application) {
    let page = app.visit("/").await;

    drop(page.assert_see("Hello"));
}

#[laravel::test(app = crate::browser_attribute::application)]
async fn a_test_whose_steps_all_ran_passes(app: Application) -> laravel::Result<()> {
    let page = app.visit("/").await.assert_see("Hello").await;
    assert_eq!(page.text(":is(p)").await, "Hello");

    Ok(())
}
