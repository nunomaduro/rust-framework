use std::time::{Duration, Instant};

use laravel::Application;
use laravel::axum::response::Html;
use laravel::foundation::ApplicationBuilder;
use laravel::routing::Router;

pub fn configure() -> ApplicationBuilder {
    Application::configure().for_testing(env!("CARGO_MANIFEST_DIR"))
}

pub fn routes(routes: impl FnOnce(&mut Router) + 'static) -> Application {
    configure()
        .with_routing(|routing, _| {
            routing.web(routes);
        })
        .create()
}

pub fn html(html: &'static str) -> Application {
    routes(move |route| {
        route.get("/", move || async move { Html(html) });
    })
}

/// Run a test in the application's scope, as `#[laravel::test]` does, for an application built inline.
pub fn browse(app: Application, test: impl AsyncFnOnce(Application)) {
    let scoped = app.clone();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("the test runtime should start")
        .block_on(scoped.scope(async move || test(app).await));
}

pub async fn failure(steps: impl IntoFuture) -> (String, Duration) {
    let started = Instant::now();
    let message = crate::support::awaited_failure(steps).await;

    (message, started.elapsed())
}
