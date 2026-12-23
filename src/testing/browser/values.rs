use std::ffi::OsStr;
use std::path::{Path, PathBuf};

/// One or several values for a browser step.
///
/// [`select`](super::InteractsWithBrowser::select), [`attach`](super::InteractsWithBrowser::attach),
/// and [`keys`](super::InteractsWithBrowser::keys) accept a string or a path. To pass several
/// values, use an array, a slice, or a `Vec`.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a value or a list of values",
    label = "expected a value or a list of them",
    note = "pass a value such as `\"Enter\"`, or a list such as `[\"ArrowDown\", \"Enter\"]`"
)]
pub trait IntoValues {
    /// Return the values, in order.
    fn into_values(self) -> Vec<String>;
}

fn value(value: impl AsRef<OsStr>) -> String {
    value.as_ref().to_string_lossy().into_owned()
}

macro_rules! one_value {
    ($($type:ty),*) => {
        $(
            impl IntoValues for $type {
                fn into_values(self) -> Vec<String> {
                    vec![value(self)]
                }
            }
        )*
    };
}

one_value!(&str, String, &String, &Path, PathBuf, &PathBuf);

impl<T: AsRef<OsStr>, const N: usize> IntoValues for [T; N] {
    fn into_values(self) -> Vec<String> {
        self.as_slice().into_values()
    }
}

impl<T: AsRef<OsStr>> IntoValues for Vec<T> {
    fn into_values(self) -> Vec<String> {
        self.as_slice().into_values()
    }
}

impl<T: AsRef<OsStr>> IntoValues for &[T] {
    fn into_values(self) -> Vec<String> {
        self.iter().map(value).collect()
    }
}

impl<T: AsRef<OsStr>, const N: usize> IntoValues for &[T; N] {
    fn into_values(self) -> Vec<String> {
        self.as_slice().into_values()
    }
}

impl<T: AsRef<OsStr>> IntoValues for &Vec<T> {
    fn into_values(self) -> Vec<String> {
        self.as_slice().into_values()
    }
}
