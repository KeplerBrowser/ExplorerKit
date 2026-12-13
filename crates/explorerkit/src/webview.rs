//! Webview handle and command facade exports.

pub use explorerkit_embedder::{NavigationError, NavigationRequest, WebViewCommand, WebViewHandle};

mod user_agent;
pub use user_agent::UserAgent;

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
