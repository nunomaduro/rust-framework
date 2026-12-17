use laravel::Application;
use laravel::axum::response::Html;
use laravel::config::Env;
use laravel::crypt::{Cipher, Encrypter};
use laravel::http::Redirect;
use laravel::testing::prelude::*;

fn application() -> Application {
    Application::configure()
        .replace_env(Env::from_iter([("APP_ENV", "testing")]))
        .with_config(|config, _| config.app.key = Some(Encrypter::generate_key(Cipher::Aes256Cbc)))
        .with_routing(|routing, _| {
            routing.web(|route| {
                route.get("/", || async { Html(r#"<h1>Sign in</h1><form method="post" action="/login"><input name="email"><button>Sign in</button></form><script>setTimeout(() => document.body.insertAdjacentHTML('beforeend', '<p id="late">Late</p>'), 800)</script>"#) });
                route.post("/login", || async { Redirect::to("/dashboard") });
                route.get("/dashboard", || async { Html("<p>Welcome back</p>") });
            });
        })
        .create()
}

#[laravel::test(app = crate::browser_smoke::application)]
async fn smoke(app: Application) {
    let page = app
        .visit("/")
        .await
        .assert_see("Late")
        .fill("email", "taylor@example.com")
        .press("Sign in")
        .assert_path_is("/dashboard")
        .assert_see("Welcome back")
        .await;
    assert!(page.url().await.ends_with("/dashboard"));
}
