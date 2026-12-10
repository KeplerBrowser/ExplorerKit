//! Webview handle and command facade exports.

pub use explorerkit_embedder::{NavigationError, NavigationRequest, WebViewCommand, WebViewHandle};

#[cfg(all(feature = "linux-webkit", target_os = "linux"))]
/// WebKitGTK child views for app-owned X11 windows.
/// With `linux-system-webview`, the module also offers a mixed Servo and WebKitGTK host.
pub mod linux;

#[cfg(all(feature = "windows-webview2", target_os = "windows"))]
/// WebView2 child views for app-owned Win32 windows.
pub mod windows;

// The system WebKit view core shared by Apple hosts. Only the macOS host uses
// it so far.
#[cfg(all(feature = "macos-webkit", target_os = "macos"))]
mod apple;

#[cfg(all(any(feature = "servo", feature = "macos-webkit"), target_os = "macos"))]
/// macOS host adapter for create-time Servo or system-WebView selection.
pub mod macos;
