use ::url::Url;
use serde_json::Value;

use super::chrome::Failure;
use crate::str::Str as _;

#[derive(Clone, Copy, Debug)]
pub(super) enum Part {
    Title,
    Url,
    Scheme,
    Host,
    Port,
    Path,
    Fragment,
}

impl Part {
    pub(super) const fn name(self) -> &'static str {
        match self {
            Self::Title => "page title",
            Self::Url => "URL",
            Self::Scheme => "scheme",
            Self::Host => "host",
            Self::Port => "port",
            Self::Path => "path",
            Self::Fragment => "fragment",
        }
    }

    pub(super) const fn operation(self) -> &'static str {
        match self {
            Self::Title => "title",
            _ => "url",
        }
    }

    pub(super) fn of(self, read: &Value) -> Result<String, Failure> {
        Ok(match self {
            Self::Title => read.as_str().unwrap_or_default().to_owned(),
            Self::Url => {
                let url = parse_url(read)?;
                let port = url.port().map(|port| format!(":{port}")).unwrap_or_default();
                let host = url.host_str().unwrap_or_default();

                format!("{}://{host}{port}{}", url.scheme(), url.path())
            }
            Self::Scheme => parse_url(read)?.scheme().to_owned(),
            Self::Host => parse_url(read)?.host_str().unwrap_or_default().to_owned(),
            Self::Port => parse_url(read)?.port_or_known_default().unwrap_or(80).to_string(),
            Self::Path => parse_url(read)?.path().to_owned(),
            Self::Fragment => parse_url(read)?.fragment().unwrap_or_default().to_owned(),
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Comparison {
    Is,
    IsNot,
    Resembles,
    ResemblesUrl,
    BeginsWith,
    EndsWith,
    Contains,
}

impl Comparison {
    pub(super) fn check(self, subject: &str, actual: &str, expected: &str) -> Result<(), Failure> {
        let (passes, wanted) = match self {
            Self::Is => (actual == expected, "to be"),
            Self::IsNot => (actual != expected, "not to be"),
            Self::Resembles => (actual.resembles(expected), "to be"),
            // `expected` may leave out the slash that ends the URL...
            Self::ResemblesUrl => (
                actual.resembles(expected) || actual.trim_end_matches('/').resembles(expected),
                "to be",
            ),
            Self::BeginsWith => (actual.starts_with(expected), "to begin with"),
            Self::EndsWith => (actual.ends_with(expected), "to end with"),
            Self::Contains => (actual.contains(expected), "to contain"),
        };
        if passes {
            return Ok(());
        }

        let found = match self {
            Self::IsNot => "it is".to_owned(),
            _ => format!("it's `{actual}`"),
        };

        Err(format!("expected the {subject} {wanted} `{expected}`, but {found}"))
    }
}

pub(super) fn parse_url(url: &Value) -> Result<Url, Failure> {
    let url = url.as_str().unwrap_or_default();

    Url::parse(url).map_err(|error| format!("the page's URL `{url}` isn't valid: {error}"))
}

pub(super) fn query_string_has(url: &Url, name: &str, expected: Option<&str>) -> Result<(), Failure> {
    let Some((_, actual)) = url.query_pairs().find(|(key, _)| key == name) else {
        return Err(format!(
            "expected the query string to have `{name}`, but the URL is `{url}`"
        ));
    };

    match expected {
        Some(expected) if actual != expected => Err(format!(
            "expected the query string's `{name}` to be `{expected}`, but it's `{actual}`"
        )),
        _ => Ok(()),
    }
}

pub(super) fn query_string_missing(url: &Url, name: &str) -> Result<(), Failure> {
    if url.query_pairs().any(|(key, _)| key == name) {
        return Err(format!(
            "expected the query string not to have `{name}`, but the URL is `{url}`"
        ));
    }

    Ok(())
}
