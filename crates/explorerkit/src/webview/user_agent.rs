/// The user agent to use when a host creates a system webview.
///
/// `UserAgent::default()` leaves the engine's value untouched. The app chooses
/// any extra products or a complete replacement. Pass it to the system host's
/// `with_system_user_agent` before creating the runtime. Use HTTP User-Agent
/// syntax ([RFC 9110 §10.1.5](https://www.rfc-editor.org/rfc/rfc9110#section-10.1.5)).
///
/// ```
/// use explorerkit::webview::UserAgent;
///
/// let extended = UserAgent::default().append("Example/1.0");
/// let replaced = UserAgent::custom("Example/1.0").append("Reader/2");
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserAgent {
    pub(super) custom: Option<String>,
    pub(super) suffix: String,
}

impl UserAgent {
    /// Replaces the entire engine user agent. The value must be nonblank
    /// and contain no control characters.
    pub fn custom(value: impl Into<String>) -> Self {
        Self {
            custom: Some(value.into()),
            suffix: String::new(),
        }
    }

    /// Appends a suffix to the chosen base, in call order, separated by a
    /// space. An empty suffix has no effect. Control characters are invalid.
    ///
    /// With the default base, Apple WebKit extends the configuration's
    /// application name. On iPad the mobile name can then appear in desktop
    /// content mode too. WebKit still generates the browser portion.
    #[must_use]
    pub fn append(mut self, suffix: impl AsRef<str>) -> Self {
        append(&mut self.suffix, suffix.as_ref());
        self
    }

    #[cfg(any(
        test,
        all(target_os = "macos", feature = "system-webview"),
        all(target_os = "ios", feature = "system-webview"),
        all(target_os = "linux", feature = "system-webview"),
        all(target_os = "windows", feature = "system-webview")
    ))]
    pub(super) fn resolve(&self, native: &str) -> Result<String, crate::host::HostError> {
        let base = self.custom.as_deref().unwrap_or(native);
        if self.custom.is_some() && (base.trim().is_empty() || base.chars().any(char::is_control))
            || self.suffix.chars().any(char::is_control)
        {
            return Err(crate::host::HostError::new("invalid user agent"));
        }
        let mut value = base.to_owned();
        append(&mut value, &self.suffix);
        Ok(value)
    }
}

fn append(value: &mut String, suffix: &str) {
    if !suffix.is_empty() {
        if !value.is_empty() {
            value.push(' ');
        }
        value.push_str(suffix);
    }
}

#[cfg(test)]
mod tests {
    use super::UserAgent;

    #[test]
    fn appends_to_the_chosen_base_in_order() {
        let native = UserAgent::default()
            .append("")
            .append("App/1")
            .append("Reader/2");
        assert_eq!(native.resolve("").unwrap(), "App/1 Reader/2");
        assert_eq!(
            native.resolve("Mobile/1").unwrap(),
            "Mobile/1 App/1 Reader/2"
        );
        assert_eq!(
            UserAgent::default().resolve("Native/1").unwrap(),
            "Native/1"
        );
        let custom = UserAgent::custom("Browser/3").append("App/1").append("");
        assert_eq!(custom.resolve("Native/1").unwrap(), "Browser/3 App/1");
    }

    #[test]
    fn rejects_invalid_input_before_it_reaches_native_code() {
        for value in ["", "   ", "App\r\nOther: header", "App\0"] {
            assert!(UserAgent::custom(value)
                .append("Extra")
                .resolve("")
                .is_err());
        }
        assert!(UserAgent::default()
            .append("A\nB")
            .resolve("Engine")
            .is_err());
    }
}
