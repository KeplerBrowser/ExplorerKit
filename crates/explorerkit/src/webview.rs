//! Webview handle and command facade exports.

pub use explorerkit_embedder::{NavigationError, NavigationRequest, WebViewCommand, WebViewHandle};

#[cfg(all(
    feature = "system-webview",
    feature = "find",
    any(target_os = "linux", target_os = "windows", target_os = "macos")
))]
mod find;

mod user_agent;
pub use user_agent::UserAgent;

#[cfg(all(
    feature = "system-webview",
    any(target_os = "linux", target_os = "windows", target_os = "macos")
))]
fn document_loaded(url: String, http_status: Option<u16>) -> Option<crate::HostEvent> {
    let (scheme, _) = url.split_once(':')?;
    (scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https")).then_some(
        crate::HostEvent::DocumentLoaded {
            url,
            http_status: http_status.filter(|code| (100..=599).contains(code)),
        },
    )
}

#[cfg(all(feature = "system-webview", target_os = "linux"))]
/// WebKitGTK child views for app-owned X11 windows.
/// With `servo` and `system-webview`, the mixed host also offers composited WebKitGTK on Wayland.
pub mod linux;

#[cfg(all(feature = "system-webview", target_os = "windows"))]
/// WebView2 child views for app-owned Win32 windows.
pub mod windows;

// The system WebKit view core shared by the macOS and iOS hosts.
#[cfg(all(
    feature = "system-webview",
    any(target_os = "macos", target_os = "ios")
))]
mod apple;

// Apple hosts re-export the identifier; a Servo-only macOS host takes one too.
#[cfg(any(
    all(
        any(feature = "servo", feature = "system-webview"),
        target_os = "macos"
    ),
    all(feature = "system-webview", target_os = "ios")
))]
mod data_store {
    /// Stable WKWebView website-data store identity supplied by the host.
    ///
    /// The identifier belongs only to WebKit. It is not a Servo profile and does
    /// not imply storage or credential transfer between engines.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub struct WebKitDataStoreIdentifier(pub [u8; 16]);

    /// The WebKit website-data store a host's system views use.
    ///
    /// Servo views ignore it.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
    pub enum WebKitDataStore {
        /// WebKit's default persistent store, on every supported iOS and macOS
        /// version. Every view in the app that uses it shares its cookies and
        /// storage, including a plain `WKWebView`. Site-data capture is
        /// unavailable for it, because WebKit gives it no identifier.
        Default,
        /// The app's named store on iOS 17 and macOS 14 and later. Before those,
        /// WebKit has no named stores: views use the default store and the
        /// identifier is unused. WebKit reserves the all-zero and 00…01 identifiers.
        Identified(WebKitDataStoreIdentifier),
    }

    impl From<WebKitDataStoreIdentifier> for WebKitDataStore {
        fn from(identifier: WebKitDataStoreIdentifier) -> Self {
            Self::Identified(identifier)
        }
    }

    impl WebKitDataStore {
        /// The identifier WebKit reports for this store; none for the default.
        #[cfg(feature = "system-webview")]
        pub(crate) fn native_identifier(self) -> Option<[u8; 16]> {
            match self {
                Self::Default => None,
                Self::Identified(identifier) => Some(identifier.0),
            }
        }
    }

    #[cfg(all(test, feature = "system-webview"))]
    mod tests {
        use super::*;

        #[test]
        fn an_identifier_names_its_store_and_the_default_store_has_none() {
            let identifier = WebKitDataStoreIdentifier([0x42; 16]);
            let store = WebKitDataStore::from(identifier);
            assert_eq!(store, WebKitDataStore::Identified(identifier));
            assert_eq!(store.native_identifier(), Some([0x42; 16]));
            assert_eq!(WebKitDataStore::Default.native_identifier(), None);
        }
    }
}

#[cfg(all(
    any(feature = "servo", feature = "system-webview"),
    target_os = "macos"
))]
/// macOS host adapter for create-time Servo or system-WebView selection.
pub mod macos;

#[cfg(all(feature = "system-webview", target_os = "ios"))]
/// System WebKit views for app-owned UIKit views.
pub mod ios;
