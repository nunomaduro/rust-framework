//! Pages in `#[laravel::test]` tests, whose runner reports steps that never ran after the test
//! ends, so an error the test returned isn't lost.

use std::process::Command;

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

// The standard harness rejects `#[should_panic]` on a test that returns a `Result`, so each of
// these calls a `#[laravel::test]` function declared inside it, which the harness doesn't collect.

#[test]
#[should_panic(expected = "the browser step `assert_see(\"Hello\")` never ran: await the page")]
#[allow(unnameable_test_items)]
fn unawaited_steps_fail_a_test_that_returns_ok() {
    #[laravel::test(app = crate::browser_attribute::application)]
    async fn returns_ok(app: Application) -> laravel::Result<()> {
        let page = app.visit("/").await;
        drop(page.assert_see("Hello"));
        // The runner collects the steps and fails the test once it ends, so the test goes on.
        app.visit("/").await.assert_see("Hello").await;

        Ok(())
    }

    let _ = returns_ok();
}

#[test]
#[should_panic(expected = "the browser step `assert_see(\"Hello\")` never ran: await the page")]
#[allow(unnameable_test_items)]
fn unawaited_steps_fail_a_test_that_returns_an_error() {
    #[laravel::test(app = crate::browser_attribute::application)]
    async fn returns_an_error(app: Application) -> laravel::Result<()> {
        let page = app.visit("/").await;
        drop(page.assert_see("Hello"));

        Err(laravel::Error::msg("the ledger is unbalanced"))
    }

    let _ = returns_an_error();
}

#[laravel::test(app = crate::browser_attribute::application)]
async fn a_test_whose_steps_all_ran_passes(app: Application) -> laravel::Result<()> {
    let page = app.visit("/").await.assert_see("Hello").await;
    assert_eq!(page.text(":is(p)").await, "Hello");

    Ok(())
}

/// The test's own error goes to stderr before the steps that never ran fail it. The test harness
/// captures stderr in-process, so this runs the test above in a process of its own.
#[test]
fn the_error_a_test_returned_is_printed_before_the_steps_that_never_ran() {
    let name = "browser_attribute::unawaited_steps_fail_a_test_that_returns_an_error";
    let output = Command::new(std::env::current_exe().expect("the test binary has a path"))
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .output()
        .expect("the test binary should run");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);

    assert!(output.status.success(), "stdout:\n{stdout}\nstderr:\n{stderr}");
    assert!(stdout.contains("1 passed"), "stdout:\n{stdout}");
    let error = stderr
        .find("the ledger is unbalanced")
        .unwrap_or_else(|| panic!("the error isn't on stderr:\n{stderr}"));
    let never_ran = stderr
        .find("never ran: await the page")
        .unwrap_or_else(|| panic!("the steps aren't on stderr:\n{stderr}"));
    assert!(error < never_ran, "stderr:\n{stderr}");
}
