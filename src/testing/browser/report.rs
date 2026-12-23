use std::fmt::Write as _;
use std::io::Write as _;
use std::panic::Location;
use std::path::PathBuf;

use super::chrome::Failure;
use super::driver;
use super::executable::flag;
use super::page::Page;

const SNAPSHOT_LINES: usize = 120;

impl Page {
    pub(super) async fn fail(&self, title: &str, location: &'static Location<'static>, failure: Failure) -> ! {
        let report = self.report(title, &failure).await;

        if flag("BROWSER_DEBUG") {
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
        let driver = &self.context.driver;
        let mut report = format!("the browser step `{title}` failed: {failure}\n");

        let mut is_stuck = driver::is_stuck(failure);
        if !is_stuck {
            match driver.eval("({ url: location.href, title: document.title })").await {
                Ok(page) => {
                    let _ = write!(report, "\nPage: {}", page["url"].as_str().unwrap_or_default());
                    if let Some(title) = page["title"].as_str().filter(|title| !title.is_empty()) {
                        let _ = write!(report, " ({title})");
                    }
                }
                Err(failure) => is_stuck = driver::is_stuck(&failure),
            }
        }

        let reported = self
            .context
            .reports()
            .iter()
            .map(|error| format!("{error:#}"))
            .collect();
        for (heading, items) in [
            ("Console messages", driver.console_messages()),
            ("JavaScript errors", driver.javascript_errors()),
            ("Errors the application reported", reported),
        ] {
            if !items.is_empty() {
                let _ = write!(report, "\n{heading}:{}", bullets(&items));
            }
        }

        if is_stuck {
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

pub(super) fn bullets(items: &[String]) -> String {
    items.iter().fold(String::new(), |mut list, item| {
        list.push_str("\n  - ");
        list.push_str(&item.replace('\n', "\n    "));
        list
    })
}

fn screenshot_path() -> PathBuf {
    let directory = super::directory().join("screenshots");
    let _ = std::fs::create_dir_all(&directory);
    let name = std::thread::current()
        .name()
        .unwrap_or("browser-test")
        .replace(|character: char| !character.is_alphanumeric() && character != '_', "-");

    directory.join(format!("{name}.png"))
}
