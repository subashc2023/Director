//! API keys held in memory. A `Secret` never shows up in Debug output, logs or API responses.

use std::env::{self, VarError};
use std::fmt;

/// An API key. `Debug` prints `[redacted]`; read the value only to put it in a request header.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    /// Reads the environment variable `name`, trimming surrounding whitespace. Unset is
    /// `Ok(None)`. Set but blank, or not UTF-8, is an error that names the variable, never the
    /// value: a key someone meant to set must not silently count as unset.
    pub fn from_env(name: &str) -> Result<Option<Self>, String> {
        Self::from_var(name, env::var(name))
    }

    fn from_var(name: &str, var: Result<String, VarError>) -> Result<Option<Self>, String> {
        match var {
            Ok(value) if value.trim().is_empty() => Err(format!(
                "{name} is set but empty; set it to a key or unset it"
            )),
            Ok(value) => Ok(Some(Self(value.trim().to_owned()))),
            Err(VarError::NotPresent) => Ok(None),
            Err(VarError::NotUnicode(_)) => Err(format!("{name} is not valid UTF-8")),
        }
    }

    /// Wraps a key the caller has already checked (`providers::check_key`) or opened.
    pub fn new(value: String) -> Self {
        Self(value)
    }

    /// The key itself, for an `Authorization` header. Never log, store or return it.
    pub fn expose(&self) -> &str {
        &self.0
    }

    #[cfg(test)]
    pub fn for_test(value: &str) -> Self {
        Self(value.to_owned())
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[redacted]")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_output_never_contains_the_value() {
        let secret = Secret::for_test("sk-or-v1-abc");
        assert_eq!(format!("{secret:?}"), "[redacted]");
        assert_eq!(format!("{:?}", Some(secret)), "Some([redacted])");
    }

    #[test]
    fn unset_is_none_and_blank_is_an_error_naming_the_variable() {
        assert!(
            Secret::from_var("K", Err(VarError::NotPresent))
                .unwrap()
                .is_none()
        );
        let key = Secret::from_var("K", Ok(" sk-1\n".into()))
            .unwrap()
            .unwrap();
        assert_eq!(key.expose(), "sk-1");
        for blank in ["", "  \t\n"] {
            let err = Secret::from_var("K", Ok(blank.into())).unwrap_err();
            assert!(err.starts_with("K "), "{err}");
        }
        let err = Secret::from_var("K", Err(VarError::NotUnicode("x".into()))).unwrap_err();
        assert!(err.starts_with("K "), "{err}");
    }
}
