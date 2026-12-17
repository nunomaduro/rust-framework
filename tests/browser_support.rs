//! What the browser tests share: applications that serve inline HTML, as Pest's tests do.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use laravel::Application;
use laravel::axum::response::Html;
use laravel::foundation::ApplicationBuilder;
use laravel::routing::Router;

/// A testing application, with an encryption key and `APP_ENV=testing`, whose base path is the
/// crate's root.
pub fn configure() -> ApplicationBuilder {
    Application::configure().for_testing(env!("CARGO_MANIFEST_DIR"))
}

/// An application with the `web` routes that `routes` registers.
pub fn routes(routes: impl FnOnce(&mut Router) + 'static) -> Application {
    configure()
        .with_routing(|routing, _| {
            routing.web(routes);
        })
        .create()
}

/// An application that serves `html` at `/`.
pub fn html(html: &'static str) -> Application {
    routes(move |route| {
        route.get("/", move || async move { Html(html) });
    })
}

/// Run a browser test on a runtime of its own, inside the application's scope, as
/// `#[laravel::test]` does, so each test can build its application from inline HTML.
pub fn browse(app: Application, test: impl AsyncFnOnce(Application)) {
    let scoped = app.clone();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the test runtime should start")
        .block_on(scoped.scope(async move || test(app).await));
}

/// Run `steps`, which must panic, and return the panic's message and how long the steps took.
pub async fn failure(steps: impl Future<Output = ()> + Send + 'static) -> (String, Duration) {
    let started = Instant::now();
    let error = tokio::spawn(steps).await.expect_err("the steps should fail");
    let elapsed = started.elapsed();
    let payload = error.into_panic();
    let message = payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| payload.downcast_ref::<&str>().map(|message| (*message).to_owned()))
        .unwrap_or_default();

    (message, elapsed)
}

/// A file in a directory of its own under the temporary directory, which the caller removes.
pub fn temporary_file(name: &str, contents: &[u8]) -> PathBuf {
    static NEXT: AtomicUsize = AtomicUsize::new(0);

    let directory = std::env::temp_dir().join(format!(
        "laravel-browser-tests-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&directory).expect("the temporary directory should be created");
    let path = directory.join(name);
    std::fs::write(&path, contents).expect("the temporary file should be written");
    path
}

/// Remove a file from [`temporary_file`] and its directory.
pub fn remove(path: &std::path::Path) {
    if let Some(directory) = path.parent() {
        let _ = std::fs::remove_dir_all(directory);
    }
}
