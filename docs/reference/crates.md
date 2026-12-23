# Crates and packages

This page lists every ExplorerKit crate and package: what it is for, what it
must not contain, and what depends on what. Use it to decide where a change
belongs.

## Dependency map

```mermaid
flowchart TD
  desktop["examples: desktop-winit, desktop-gpui"] --> explorerkit
  rnmac["react-native-explorerkit (macOS)"] --> appleffi["explorerkit-ffi"]
  appleffi --> explorerkit
  rnandroid["react-native-explorerkit (Android)"] --> androidmodule["Android Gradle module<br/>crates/explorerkit-host-android/android"]
  kotlin["examples: android-kotlin-browser, android-native-example"] --> androidmodule
  androidmodule --> hostandroid["explorerkit-host-android"]
  rnios["react-native-explorerkit (iOS)"] --> appleffi
  explorerkit --> embedder["explorerkit-embedder"]
  explorerkit --> host["explorerkit-host"]
  hostandroid --> embedder
  hostandroid --> host
  appleffi --> embedder
  embedder --> host
  embedder -. "servo feature" .-> servo(("Servo"))
```

Rules for this graph:

- `explorerkit-host` depends on no other ExplorerKit crate.
- Nothing depends back up on `explorerkit` except `explorerkit-ffi` and native apps.
- Servo is only reachable through the `servo` feature.
- Do not add crates named `explorerkit-core`, `explorerkit-protocol`, or
  `explorerkit-jni` unless an accepted decision changes this map.

## Rust crates

All crates live in `crates/` and build from `crates/Cargo.toml`.

| Crate | Purpose | Must not contain |
| --- | --- | --- |
| `explorerkit` | The public Rust API for native apps: `runtime`, `webview`, `surface`, `controls`, `events`, `input`, `host`, and `site_data` modules, plus a few common types at the root. `SurfaceHost` requires `servo`. On macOS, `MacOsViewHost` supports the engines selected at build time; see [macOS build selection](macos-system-webview.md#set-up). On iOS, `IosViewHost` runs system WebKit views in app-owned `UIView`s; see [iOS system WebKit](capabilities.md#ios-system-webkit-rust). | React Native code, Android framework objects, generated bindings, blanket re-exports of internal crates, or `winit`, GPUI, or raw Servo rendering types in its public API |
| `explorerkit-embedder` | The shared core: `Runtime`, the command parser, events and the event bridge, page prompt state, and (with `servo`) the Servo engine, web view, and delegate integration | Android lifecycle, React Native ergonomics, generated bindings, or platform UI |
| `explorerkit-host` | Host-neutral surface types: `HostSurface`, `SurfaceViewport`, `NativeSurface`, `OffscreenSurface`, `SurfaceTarget`, `SurfaceDelegate`, and friends | Platform implementations, JNI, React Native APIs, Servo internals, or a dependency on `explorerkit-embedder` |
| `explorerkit-host-android` | The Android host: `ANativeWindow` rendering, frame updates, IME, clipboard, permission and picker requests, and the JNI and C entry points. Builds `libexplorerkit_host_android.so`. Its Gradle module holds the shared Kotlin layer, including the shared view. It shows no UI unless a host asks for its optional picker dialogs. | The public Rust API or React Native APIs |
| `explorerkit-ffi` | ExplorerKitFFI: a C boundary where a runtime holds many views by handle, with per-view failure. Each build compiles in the engines its [engine features](#rust-engine-features) name; an engine not compiled in returns UNSUPPORTED. On macOS it drives `MacOsViewHost`, so one runtime can hold Servo and system WebKit views; on iOS it drives `IosViewHost`. The React Native macOS adapter uses its Servo views, the iOS adapter its system web views | React Native APIs or any stable ABI promise |

`explorerkit` is meant to be the only crate a native Rust app imports. Every
re-export is part of its public contract, so avoid `pub use internal::*`.

Prompt payloads that mirror Servo's delegate API (dialogs, navigation policy,
permissions, select elements) are defined once in `explorerkit-embedder`, and
`explorerkit::controls` re-exports them. Keep one definition of each type.

`explorerkit-host-android` stays separate from `explorerkit-host` because JNI,
`ANativeWindow`, `cdylib` packaging, and Android lifecycle are heavy
platform details. Move shared host-neutral pieces down into `explorerkit-host`
instead of moving Android code up.

The `explorerkit` API is stable enough for this repository's examples, but it is
not a semver-stable SDK yet.

## Rust engine features

The `explorerkit` default feature set compiles in no engine. Enable `servo` for
the Servo engine on supported targets. Enable `system-webview` for the system web view
of your target.

| Target | Host selected by `system-webview` |
| --- | --- |
| macOS | [AppKit WebKit](macos-system-webview.md#set-up) |
| iOS | [UIKit WebKit](capabilities.md#ios-system-webkit-rust) |
| Linux | [WebKitGTK](../platforms/desktop.md#package-webkitgtk-on-linux) |
| Windows | [WebView2](../platforms/desktop.md#open-an-ordinary-windows-page-with-webview2) |

On other targets, `system-webview` adds no host. Enable both `servo` and
`system-webview` to build the two engines into one host on macOS and Linux.

`private-api` is the one default feature. It compiles in calls to platform API
that the platform does not publish. Today all of them are in the macOS system
web view:

| Gated by `private-api` | Without it |
| --- | --- |
| The [favicon](macos-system-webview.md#favicons) loading delegate when `favicon` is enabled | Views report no favicons |
| The [password save](macos-system-webview.md#password-save-offers) input delegate when `password-autosave` is enabled | Save offers are unsupported |
| The [popup hint](macos-system-webview.md#popups-and-new-windows) from `_wantsPopup` | `wants_popup` is `None`, as on Servo |
| The Web Inspector's in-page tools in debug builds | Safari's Web Inspector still attaches |
| [`webkit-automation`](macos-webkit-automation.md), which enables it | Not available |

For a build that must name no private API, such as one for a store, set
`default-features = false` on every dependency on `explorerkit` and name the
engines. The API stays the same. A debug build prints one line saying what is
off when it creates its first macOS system web view; a release build is
silent. This removes the calls; it is not store validation. Cargo features add together,
so one dependency that keeps the defaults turns `private-api` back on.

`explorerkit-ffi` takes the two engine features and `private-api`, with none by
default, and passes them to `explorerkit`. A build without an engine still creates runtimes and
refuses every view as UNSUPPORTED. Servo does not build for iOS yet, so `servo`
there adds no engine.

These features replace the earlier per-platform names. When migrating a
manifest, keep any separate `servo` opt-in, and add `servo` explicitly where
you used one of the pair features.

| Earlier feature | Replace with |
| --- | --- |
| `macos-webkit`, `ios-webkit`, `linux-webkit`, `windows-webview2` | `system-webview` |
| `macos-system-webview`, `linux-system-webview` | `servo` and `system-webview` |
| `macos-webkit-automation` | `webkit-automation` |

### Optional system view scripts

With or without defaults, `system-webview` alone injects no ExplorerKit
JavaScript into ordinary browsing documents. This leaves page scripts,
explicit host evaluation and explicit automation subscriptions unchanged.

To keep the previous desktop behavior, add the features you use to your
existing `explorerkit` dependency. Keep `servo` if you use both engines.
For example, an app beside an ExplorerKit checkout can enable Find and icons.

```toml
[dependencies.explorerkit]
path = "../ExplorerKit/crates/explorerkit"
features = ["system-webview", "find", "favicon"]
```

- [Find in page](capabilities.md#find-in-page) requires `find`. On Linux,
  this also registers a private document identity script at document start.
- [macOS WebKit icons](capabilities.md#favicons) require both `favicon` and
  `private-api`. The latter is on by default. With defaults off, add
  `private-api` explicitly only if you accept the private interfaces above.
  Without it, `favicon` has no effect.
- [Password autofill](capabilities.md#password-autofill) requires `password-autofill`. The host
  must request recognition each time. On Windows the same feature also enables
  [named password profiles](../platforms/desktop.md#choose-password-storage-for-a-named-profile).
  The host opts in separately for each store.
- [macOS password save offers](capabilities.md#password-save-offers) require
  `password-autosave`, `private-api` and a separate per-view registration.
  Registered views check submission metadata in an isolated world.
  Only the offer is automatic. Your app must get the user's confirmation
  before saving or updating a password. If your manifest uses
  `password-save`, replace it with `password-autosave`.
- On Windows, `password-autofill` enables the `Host` choice and
  `password-autosave` enables the native `WebView2` choice. Enable both to
  [choose either manager](../platforms/desktop.md#choose-a-windows-password-manager)
  or to [review a Fill in your app](../platforms/desktop.md#review-a-windows-fill).
  Neither needs `private-api`.

Each opt-in leaves the other features, engines and private APIs unchanged. For desktop
Find without private APIs, use this configuration instead.

```toml
[dependencies.explorerkit]
path = "../ExplorerKit/crates/explorerkit"
default-features = false
features = ["system-webview", "find"]
```

Cargo combines feature requests for the same package. Check the final
app with `cargo tree -e features -i explorerkit`. One dependency can
enable a script for every system view that supports that capability.

## Where engine integration lives

| File | What it does |
| --- | --- |
| `explorerkit-embedder/src/runtime.rs` | `Runtime`: view membership, attach, resize, detach, commands, input, updates, and events, without any windowing toolkit |
| `explorerkit-embedder/src/servo_webview.rs` | Wraps Servo's `WebViewBuilder` and `WebView`: scale, resize, commands, input, `Servo::spin_event_loop`, paint, and present. Also owns the one-per-process engine. |
| `explorerkit-embedder/src/servo_webview_adapter.rs` | Implements Servo's `WebViewDelegate`, and keeps pending prompt state |
| `explorerkit-embedder/src/servo_adapter.rs` | Servo-free state for translating delegate calls into ExplorerKit events |
| `explorerkit/src/surface_host.rs` | `SurfaceHost`: Servo rendering contexts for native and offscreen targets |
| `explorerkit/src/surface/macos/exportable.rs` | The macOS exportable `RenderingContext` and its IOSurface pool |
| `explorerkit/src/webview/windows.rs` | `WindowsWebView2Host` mounts native WebView2 controllers and routes document requests, dialogs and close events through the Rust Runtime. |
| `explorerkit/src/webview/macos.rs` | `MacOsViewHost`: Servo or system WebKit per view, and the AppKit shell for system views |
| `explorerkit/src/webview/apple.rs` | The system WebKit view core: callbacks, navigation policy, dialogs, JavaScript, observation, site data and commands, calling only Foundation and WebKit APIs and no private WebKit interfaces. The AppKit shell in `macos` and the UIKit shell in `ios` place its views; `apple/ui_delegate.rs` holds the shared `WKUIDelegate`. On iOS, `apple/wk_web_view.rs` declares `WKWebView`, which objc2-web-kit binds only for AppKit |
| `explorerkit/src/webview/linux.rs` | `LinuxX11ViewHost`: WebKitGTK views in app-owned X11 windows. With `servo` too, `linux/mixed.rs` adds `LinuxViewHost`: Servo or WebKitGTK per view, on X11 or composited on Wayland |
| `explorerkit/src/webview/ios.rs` | `IosViewHost`: system WebKit views in app-owned `UIView`s, with the UIKit shell in `ios/uikit.rs` |
| `explorerkit-host-android/src/android_backend.rs` | Android rendering context, clipboard, and platform services |

The Servo APIs ExplorerKit builds on:

- `WebViewBuilder::new(&servo, Rc<dyn RenderingContext>)`, with `.delegate`,
  `.clipboard_delegate`, `.url`, and `.hidpi_scale_factor`. Servo renders into
  a context the embedder provides, not into a window of its own.
- `WebView::load`, `reload`, `go_back`, `go_forward`, `focus`, `blur`,
  `resize`, `notify_input_event`, and `paint`.
- `Servo::spin_event_loop`, which the host calls from its own loop.
- `WebViewDelegate`: frame-ready, URL, title, favicon, status, load, history,
  focus, cursor, fullscreen, crash, navigation policy (`request_navigation`),
  popups (`request_create_new`), permissions, and embedder controls.
  `load_web_resource` is resource interception, not popup routing.
- `WindowRenderingContext::new_with_refresh_driver(display, window, size,
  refresh_driver)`, plus `resize`, `present`, `take_window`, and `set_window`.
  Servo marks the last two as temporary.
- `OffscreenRenderingContext`, created from a `WindowRenderingContext`, with
  `read_to_image` and a parent blit callback.
- The public `RenderingContext` trait, which lets ExplorerKit's macOS exportable
  context own surfman `GPUOnly` surfaces without touching compositor
  internals.

## Naming

- Use **surface** for anything Servo draws into. Servo and surfman already use
  the word for native, offscreen, and texture targets.
- App-provided callbacks are **delegates**, as in `SurfaceDelegate`, following
  CEF and Gecko. Don't add a generic `services` module.
- Use Servo's names for Servo concepts, and say so when an adapter adds a name
  of its own, such as `onCreateNewWebViewRequested`.
- Write the project name as **ExplorerKit** in prose and in type names, such
  as `ExplorerKitEvent`. View and adapter types use the shorter `Explorer`
  prefix, such as `ExplorerView` and `ExplorerHostView`. Crates, packages, and C functions use lowercase
  `explorerkit`, such as `explorerkit-ffi` and `explorerkit_ffi_view_create`.

## Android Gradle module

`crates/explorerkit-host-android/android` is a Gradle library that sits below
every Android app:

- It runs `cargo ndk` for `arm64-v8a` and `x86_64` and packages
  `libexplorerkit_host_android.so` and `libc++_shared.so` into one release AAR.
- It holds the shared Kotlin layer: `ExplorerHostView` (the shared view),
  `ExplorerInputPickerDialogs` (optional picker dialogs), `JniServoHost`,
  `ExplorerViewBinding`, `ExplorerSurfaceLifecycleCoordinator`,
  `ExplorerHostEventBridge` (event decoding), and
  `ExplorerInputPickerValues`.
- The React Native adapter and both Kotlin examples use it.

It is repository-local and not a stable Kotlin SDK. Android host and JNI code
should grow here, not in the React Native package or the examples.

## React Native package

`packages/react-native-explorerkit` is published as `react-native-explorerkit`
(not yet on npm). It contains:

| Path | Contents |
| --- | --- |
| `src/ExplorerView.tsx`, `src/ExplorerViewNativeComponent.ts` | The `<ExplorerView>` component and its Fabric Codegen spec |
| `android/` | The Kotlin Fabric view (`ExplorerView.kt`), a subclass of the Android Gradle module's `ExplorerHostView`, plus the staged AAR in `android/libs/` |
| `ios/` | The Fabric view (`ExplorerView.mm`), the Swift view above ExplorerKitFFI (`ExplorerWebView.swift`), and the prebuilt `system-webview` `ExplorerKitFFI.xcframework` |
| `macos/` | The AppKit adapter, used only from source (not in the npm package) |
| `scripts/` | Packaging and validation scripts |

The package owns the component's props, events, commands, and refs, and the
thin platform adapters. It must not contain Servo delegate logic, controller
semantics, Android host code, a separate TurboModule, or example app behavior.
Its view API uses Fabric commands on the mounted component.

## Examples

Examples prove that the layers work. They stay thin and may change without
notice.

| Example | Uses |
| --- | --- |
| `examples/desktop-winit` | `explorerkit` only, with an app-owned `winit` window and loop |
| `examples/desktop-gpui` | `explorerkit` only, with `AppKitChildSurface` for a GPUI layout slot |
| `examples/android-native-example` | The Android Gradle module, without React Native |
| `examples/android-kotlin-browser` | The same sources as `android-native-example`, under another app name |
| `examples/react-native-app` | `react-native-explorerkit` on Android and iOS |
| `examples/react-native-macos-app` | `react-native-explorerkit` on macOS |
| `examples/react-native-example-app` | Shared browser UI for the React Native examples |
| `examples/fixtures` | Shared test pages |

## Native library and package names

| Thing | Name |
| --- | --- |
| Android native library | `explorerkit_host_android` (`libexplorerkit_host_android.so`) |
| Android Gradle project | `:explorerkit-host-android` |
| macOS binary, `servo` engine set | `ExplorerKitFFI.xcframework` (dynamic `ExplorerKitFFI.framework` force-loaded from `libexplorerkit_ffi.a`, module `ExplorerKitFFI`; archive and SBOM `ExplorerKit-apple-servo`) |
| iOS binary, `system-webview` engine set | `ExplorerKitFFI.xcframework` (dynamic `ExplorerKitFFI.framework` slices for iOS devices and the simulator, same header and module as the Servo one; artifact and SBOM `ExplorerKit-apple-system-webview`; vendored without debug symbols in the React Native iOS pod) |
| CocoaPods pod (iOS) | `ExplorerKit` |
| CocoaPods pod (macOS, repository only) | `ExplorerKitMacOS` |
| npm package | `react-native-explorerkit` |

## Other folders

| Folder | Contents |
| --- | --- |
| `crates/vendor/tikv-jemalloc-sys` | Patched allocator build for modern Android NDKs |
| `patches/` | Temporary dependency patches for the GPUI example, and the macOS automation helper's patches in `patches/minidriver` |
| `distribution/apple` | Builds `ExplorerKitFFI.xcframework` for an engine set: `servo` with the macOS slice and the `ExplorerKitMacOSBinary` pod's release, `system-webview` with iOS slices. Also the SBOM tool, the private-API scan and the privacy manifest |
| `.github/workflows/apple-xcframework.yml` | A manually started workflow with a job per engine set. `servo` checks, builds, and attests the macOS framework and its binary pod release; `system-webview` checks and builds the iOS framework and runs it in an iOS simulator, not attested and not for release |
| `upstream/servo` | Pinned Servo source, for reference only |

See [Dependencies](dependencies.md) for why each patch exists.
