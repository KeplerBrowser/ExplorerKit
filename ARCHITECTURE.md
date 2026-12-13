# How ExplorerKit works

ExplorerKit sits between your app and Servo, a web engine built for embedding.
Like CEF, it lets your app own everything the user sees around the page. Where
Servo isn't ready yet, a view can run on the platform's own web view through a
compatibility layer, behind the same API. ExplorerKit's Rust core owns the
browser logic, and a thin adapter on each platform connects it to your app.
This page explains the layers, the rules we keep, and how a request travels
through the code.

## The big picture

```mermaid
flowchart TD
  app["Your app<br/>windows, tabs, toolbars, layout"]
  subgraph adapters["Platform adapters (thin)"]
    rn["React Native ExplorerView<br/>Android · iOS · macOS"]
    kotlin["Android Kotlin layer"]
    rust["Rust facade: explorerkit"]
  end
  subgraph core["ExplorerKit core (Rust)"]
    controller["Commands, events,<br/>page prompts"]
    runtime["Runtime: views, surfaces, engine lifetime"]
  end
  servo(("Servo"))
  webkit(("System web view<br/>compatibility layer"))

  app --> rn
  app --> kotlin
  app --> rust
  rn --> controller
  kotlin --> controller
  rust --> runtime
  controller --> runtime
  runtime --> servo
  runtime -. "macOS: per view" .-> webkit
  runtime -. "iOS: Rust apps" .-> webkit
  runtime -. "Linux: per view on X11 or Wayland" .-> webkit
  runtime -. "Windows: direct Win32 controller" .-> webview2((WebView2))
  controller -. "iOS: portable controller" .-> webkit
```

Servo is the engine. The platform's own web view is a compatibility layer
for what Servo can't do yet. Native Rust apps on macOS choose which engines
to compile and, when both are included, choose per view. See
[macOS build selection](docs/reference/macos-system-webview.md#set-up).
Linux apps can also [choose per view](docs/platforms/desktop.md#use-servo-and-webkitgtk-in-one-linux-runtime)
when their runtime supports both engines, or use the standalone WebKitGTK
host on X11. Linux Wayland hosts can composite WebKitGTK frames in the app.
Windows apps can use Servo or create a standalone
[WebView2 host](docs/platforms/desktop.md#open-an-ordinary-windows-page-with-webview2).
Android uses Servo. On iOS, the
portable Rust controller drives `WKWebView`. A Rust iOS app can run system
WebKit views under `Runtime` with `IosViewHost`. See
[iOS system WebKit](docs/reference/capabilities.md#ios-system-webkit-rust).

## The layers

| Layer | Owns | Lives in |
| --- | --- | --- |
| **Your app** | Windows, tabs, menus, toolbars, layout, the event loop, and how prompts look | Your code |
| **Adapter** | Native views and handles, input translation, threads, presenting UI, native completion objects | `packages/react-native-explorerkit`, `crates/explorerkit-host-android/android`, `crates/explorerkit-ffi` |
| **Core** | Command names and validation, request IDs, pending prompts, answer checking, web view and surface lifetimes | `crates/explorerkit-embedder`, `crates/explorerkit`, `crates/explorerkit-host` |
| **Engine** | Rendering, networking, storage, and page execution | Servo (crates.io `servo` 0.6.0), `WKWebView` on Apple platforms, WebKitGTK on Linux, and WebView2 on Windows |

## Principles

These are the rules the code must follow. A change that breaks one needs an
accepted design decision first.

1. **Your app owns the product.** Windows, tabs, menus, chrome, layout, and the
   event loop belong to the app. ExplorerKit never opens a top-level window or
   creates tabs. It draws into the window, view, or buffer the app gives it.

2. **Servo first; the system web view is a compatibility layer.** Each web
   view runs on Servo or, where a platform offers the compatibility layer, on
   the platform's own web view. Native Rust apps on macOS and Linux choose the
   engine at view creation, and ExplorerKit never switches on its own. The
   compatibility layer lets apps ship while Servo matures; it is not a second
   engine to design for.

3. **Browser logic lives in Rust, once.** Command names, field validation,
   request IDs, pending prompts, and answer checking are written in Rust and
   shared by every platform. Writing them once is what keeps them consistent.
   macOS system views share Rust's navigation and simple-dialog records and
   answer checking; see
   [page dialogs](docs/reference/macos-system-webview.md#page-dialogs).

4. **Adapters stay thin.** Platform code owns only what the platform forces on
   it: views, native handles, input translation, presentation, threads, and
   native completion objects. Adapters carry messages; they don't decide what
   messages mean. Callbacks in React Native or Kotlin supply answers and UI,
   but are never the source of truth for a pending prompt.

5. **One way in for browser control.** Commands and prompt answers travel as
   one versioned JSON envelope, parsed only by `ControllerCommand` in Rust.
   Surfaces, input, and the update loop have their own APIs and stay out of
   the envelope.
   The opt-in macOS WebKit automation adapter connects standard WebDriver
   clients to the engine's native protocol dispatcher. It does not translate
   that protocol into a second SDK command language. Rust prepares ordinary
   views before native creation and owns their lifetimes and pending dialogs;
   minidriver and WebKit own protocol validation, execution and replies.

6. **A web view outlives its surface.** A web view can exist before, between,
   and after surfaces. Detaching keeps its page and state. Disposing it makes
   later commands fail with an explicit error, never act on a stale object.

7. **No orphaned prompts; deny what's risky.** Every prompt ends with the
   app's answer, or with the engine's own default when nobody handles it or
   the view goes away. ExplorerKit adds no timers and makes up no answers.
   Risky capabilities, such as permission requests, are denied by default.
   Known gap: the iOS adapter and the React Native adapter on Android still
   add timers or answer on their own; see
   [Fallbacks](docs/concepts/controller.md#fallbacks).

8. **Servo starts once per process.** It runs on one UI thread and cannot
   restart. The host app decides when it shuts down. ExplorerKit never shuts it
   down on its own.

9. **Servo-first APIs.** Design every public API for Servo first and use each
   engine's published native interfaces. A feature may ship on the engines
   and platforms that support it, including the compatibility layer. Document
   those limits and return an explicit unavailable error on unsupported paths
   instead of faking success. Build on Servo's published crates.io release,
   use Servo's names for Servo concepts, and follow servoshell's embedding
   patterns. Diverge only on purpose, and say why.

10. **Claim only what's proven.** A capability counts as supported only when
    there is evidence for it in [Testing and validation](docs/reference/testing.md).
    [What works where](docs/reference/capabilities.md) is the single source of
    truth for support claims.

11. **Prefer standards over custom browser behavior.** For web-facing behavior,
    start with the applicable normative specification and reuse the engine's
    implementation through its native interface. Use WHATWG's
    [HTML](https://html.spec.whatwg.org/), [DOM](https://dom.spec.whatwg.org/),
    [URL](https://url.spec.whatwg.org/) and [Fetch](https://fetch.spec.whatwg.org/)
    standards; the relevant [W3C specification](https://www.w3.org/TR/), including
    CSS and SVG; [ECMAScript](https://tc39.es/ecma262/) for JavaScript; and the
    applicable [IETF standard](https://www.rfc-editor.org/standards) for protocols.
    Follow the specification's references and distinguish normative requirements,
    optional behavior and draft proposals. Native embedding, ownership and
    threading follow the library or platform's documented API contract.

    Cite the exact relevant section in design decisions and derive acceptance
    checks from it; use relevant [Web Platform Tests](https://web-platform-tests.org/)
    as conformance evidence where available. Browser observations and engine
    source explain implementation and compatibility, but do not silently replace
    the standard. If an engine or its embedding API cannot provide the behavior,
    record the concrete gap and propose the smallest supported solution. Keep
    unsupported paths explicit under principle 9. Deliberate deviations need the
    existing design approval process; do not recreate engine machinery or add
    a new approval gate for ordinary standards-aligned work. Product choices
    left open by the specification remain with the host app.

## Paths through the code

```text
Native Rust app
  → explorerkit (Runtime with a concrete platform host)
  → explorerkit-embedder + explorerkit-host
  → Servo, system WebKit, or Windows WebView2

React Native on Android
  → react-native-explorerkit (ExplorerView.kt)
  → Android Gradle module (ExplorerHostView, ExplorerViewBinding, JNI)
  → explorerkit-host-android
  → explorerkit-embedder
  → Servo

Kotlin app on Android
  → Android Gradle module (ExplorerHostView, ExplorerViewBinding, JNI)
  → explorerkit-host-android
  → explorerkit-embedder
  → Servo

React Native on iOS
  → react-native-explorerkit (ExplorerView.mm)
  → explorerkit-controller-ffi (portable controller, no Servo)
  → effects applied to WKWebView

React Native on macOS (prototype)
  → react-native-explorerkit (macos/ExplorerView.mm)
  → explorerkit-ffi (ExplorerKitFFI: runtime and view handles)
  → explorerkit + explorerkit-embedder
  → Servo
```

React Native defines one `<ExplorerView>` with one set of props, events, and
commands. Each platform maps it to its engine. React Native is one adapter
among several, not the center of the design: the Android Kotlin layer is
shared by the React Native adapter and the plain Kotlin examples.

## A request, end to end

Here is what happens when a page calls `confirm("Delete?")` inside a React
Native app on Android:

1. Servo calls ExplorerKit's `WebViewDelegate` with a dialog request.
2. Rust records a pending dialog with a new ID, such as `dialog-1`, and queues
   a `simpleDialogRequested` event.
3. On the next frame, the Kotlin adapter drains events and sends
   `onJavaScriptDialogRequested` to JavaScript.
4. Your `onJavaScriptDialog` handler shows a dialog and calls
   `request.confirm()`.
5. The component sends
   `{"version":1,"command":"resolveSimpleDialog","dialogId":"dialog-1","confirmed":true,"promptValue":null}`
   to the native view, which passes it through JNI unchanged.
6. Rust parses the envelope, checks that `dialog-1` is still pending on this
   view, and answers Servo. The page's `confirm()` returns `true`.

If there is no handler, step 4 shows a native Android dialog instead, and its
answer takes the same path from step 5. On iOS, steps 1 to 3 start from a
WebKit callback, and in step 6 the Rust controller tells Objective-C++ which
stored WebKit completion handler to call.

## Repository map

```text
crates/                          Rust crates (one Cargo workspace)
  explorerkit/                      Public Rust API for native apps
  explorerkit-embedder/             Shared core and Servo integration
  explorerkit-host/                 Host-neutral surface types
  explorerkit-host-android/         Android host (Rust) and its Gradle module
  explorerkit-ffi/                  ExplorerKitFFI: runtime and view handles
  explorerkit-controller-ffi/       Servo-free controller for iOS
packages/react-native-explorerkit/  The React Native package
examples/                        Example apps and shared test pages
docs/                            Documentation
distribution/                    Scripts that build the Apple binaries
patches/, crates/vendor/         Temporary dependency patches
upstream/servo/                  Pinned Servo source, for reference only
```

Apple binaries of `explorerkit-ffi` follow two axes that never mix:

- **Platform** is the Rust target. It becomes a slice of an
  `ExplorerKitFFI.xcframework`, and Xcode picks the slice.
- **Engines** decide which build of the same library it is, and the app
  developer picks the build. A store rule is the app's reason to pick one;
  ExplorerKit does not assume it.

Every build is one library with one contract: the same header, module and
functions. The app asks for an engine per view, and an engine not compiled into
the build returns `UNSUPPORTED`. There is one XCFramework per engine set, with a
slice for every platform where that set is built. The `servo` set (Servo; later
also the system web view where there is one) has a macOS slice, built with
`servo` only today. The boundary and the script can already host the system
web view there, and a build without the `private-api` feature leaves out the
macOS host's private WebKit selectors; adding the system web view to the slice
is not decided yet (see the `servo` row in `distribution/apple/build-xcframework.sh`). The `system-webview` set has iOS device and simulator
slices. One script builds both (`distribution/apple/`). Later, sets only gain slices: `system-webview`
a macOS one ([#40](https://github.com/KeplerBrowser/ExplorerKit/issues/40)) and
`servo` an iOS one ([#10](https://github.com/KeplerBrowser/ExplorerKit/issues/10)). Only the
`servo` set's macOS XCFramework ships today; the `system-webview` one replaces the iOS controller
framework (`distribution/ios/`) at stage 3. Engines are the Cargo features `servo` and
`system-webview` of `explorerkit-ffi`; on macOS a build with both can hold views of both
in one runtime.

Each crate's job and dependency rules are in
[Crates and packages](docs/reference/crates.md).

## Where to go next

| To learn about | Read |
| --- | --- |
| The engine, web views, threads, and profiles | [Runtime and views](docs/concepts/runtime.md) |
| Drawing into windows, views, and buffers | [Surfaces](docs/concepts/surfaces.md) |
| Commands, events, prompts, and fallbacks | [Commands, events, and page prompts](docs/concepts/controller.md) |
| Each crate's job and dependency rules | [Crates and packages](docs/reference/crates.md) |
| Support on each platform | [What works where](docs/reference/capabilities.md) |

## Glossary

| Term | Meaning |
| --- | --- |
| **Web view** | One browsing context: a page, its history, and its pending prompts. Identified by a `WebViewHandle`. |
| **Surface** | Where a web view draws: a native window or view, or an offscreen buffer. |
| **Runtime** | The Rust object that owns web views and routes commands and events. |
| **Host** | The platform implementation behind a runtime, such as `SurfaceHost` on desktop or the Android host. |
| **Adapter** | Platform code that connects an app framework to the core, such as the React Native view on Android. |
| **Controller** | The Rust code that owns commands, request IDs, and pending prompts for one web view. |
| **Portable controller** | The Servo-free controller used on iOS, built from `explorerkit-embedder` without the `servo` feature. |
| **Page prompt** | A question the page asks the app: navigation policy, dialogs, menus, pickers, permissions. Servo calls many of these *embedder controls*. |
| **Compatibility layer** | The platform's own web view (WebKit on iOS and macOS), used behind the same API where Servo isn't ready yet. |
| **Command envelope** | The JSON object `{"version":1,"command":...}` that carries commands and prompt answers into Rust. |
| **Event bridge** | The structured JSON stream that carries events out of Rust to adapters. |
