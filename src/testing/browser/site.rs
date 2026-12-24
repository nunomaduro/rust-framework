use ::url::{Host, Url};

use crate::foundation::Application;

/// The addresses where the test's own application answers.
#[derive(Clone, Debug)]
pub(super) struct Site {
    /// The URL that a visit's paths open at.
    pub(super) url: Url,
    app_host: String,
    /// The hosts beyond `APP_URL`'s and its subdomains, such as `{account}.example.com`.
    hosts: Vec<String>,
}

impl Site {
    pub(super) fn new(application: &Application, host: Option<&Host>) -> Self {
        let app_url = &application.config().app.url;
        let mut url = Url::parse(app_url).and_then(|url| url.join("/")).unwrap_or_else(|_| {
            panic!("`APP_URL` must be a full URL, such as `http://localhost`, but it's `{app_url}`")
        });

        let app_host = url.host_str().unwrap_or_default().to_owned();
        let mut hosts: Vec<String> = application
            .routes()
            .iter()
            .filter_map(|route| route.domain.clone())
            .collect();
        if let Some(host) = host {
            let host = host.to_string();
            url.set_host(Some(&host)).expect("a parsed host is valid");
            hosts.push(host);
        }

        Self { url, app_host, hosts }
    }

    pub(super) fn answers(&self, host: &str, port: u16) -> bool {
        (matches!(port, 80 | 443) || self.url.port_or_known_default() == Some(port))
            && (is_within(host, without_brackets(&self.app_host))
                || self
                    .hosts
                    .iter()
                    .any(|pattern| matches(without_brackets(pattern), host)))
    }

    pub(super) fn resolve(&self, url: &str) -> String {
        self.with_scheme(url)
            .or_else(|| self.url.join(url).ok())
            .map_or_else(|| url.to_owned(), String::from)
    }

    /// Complete a URL that starts with one of the application's hosts, such as `example.com/about`.
    fn with_scheme(&self, input: &str) -> Option<Url> {
        // The parser would take the first part of a path for a host...
        if input.starts_with('/') {
            return None;
        }

        let mut url = Url::parse(&format!("{}://{input}", self.url.scheme())).ok()?;
        if !self.answers(without_brackets(url.host_str()?), url.port_or_known_default()?) {
            return None;
        }

        // The parser drops an explicit default port, so check the original authority before inheriting APP_URL's port...
        let authority = input.split(['/', '\\', '?', '#']).next()?;
        let has_port = authority
            .rsplit_once(':')
            .is_some_and(|(_, port)| port.parse::<u16>().is_ok());
        if url.port().is_none() && !has_port {
            url.set_port(self.url.port()).ok()?;
        }

        Some(url)
    }
}

/// Return whether `host` is `parent` or one of its subdomains.
pub(super) fn is_within(host: &str, parent: &str) -> bool {
    host.strip_suffix(parent)
        .is_some_and(|subdomain| subdomain.is_empty() || subdomain.ends_with('.'))
}

/// Remove the brackets that a URL keeps around an IPv6 address, since Chrome sends it without them.
pub(super) fn without_brackets(host: &str) -> &str {
    host.trim_matches(['[', ']'])
}

fn matches(pattern: &str, host: &str) -> bool {
    pattern.split('.').count() == host.split('.').count()
        && pattern
            .split('.')
            .zip(host.split('.'))
            .all(|(pattern, label)| pattern.starts_with('{') || pattern.eq_ignore_ascii_case(label))
}
