# What works where

This page lists every capability and whether it works on each platform. It is
the single source of truth for support claims. If another page disagrees, this
page wins, and the other page should be fixed.

- **Android** means the Servo-backed path: React Native or Kotlin on the
  shared Android host. The host reports prompts and checks answers; the native
  fallback UI for dialogs, menus, pickers, and permission prompts comes from
  the React Native adapter. Kotlin apps get the same events and build their
  own UI.
- **iOS** means the React Native `<ExplorerView>` on `WKWebView`.
- **Native Rust** means a Rust app using the `explorerkit` crate with Servo,
  tested on macOS.
- Views that a macOS Rust app runs on the system web view have their own
  list in [macOS system web view](macos-system-webview.md).
- The Linux WebKitGTK hosts have their own [capability list](#linux-webkitgtk).
- The Windows WebView2 host has its own [capability list](#windows-webview2).
- Rust iOS apps on `IosViewHost` have their own
  [capability list](#ios-system-webkit-rust).

The React Native macOS prototype is left out: it uses the same Servo path as
native Rust, but its React Native wiring is incomplete and not supported.

## Summary

✅ works · 🟡 partial · ➖ not supported yet

| Capability | Android | iOS | Native Rust |
| --- | :---: | :---: | :---: |
| Render pages, navigate, attach and detach surfaces | ✅ | ✅ | ✅ |
| Commands: load, reload, back, forward, focus, blur | ✅ | ✅ | ✅ |
| URL, title, load, and history events | ✅ | ✅ | ✅ |
| Status text, cursor, fullscreen, crash, and error events | ✅ | 🟡 crash and error | ✅ |
| Favicon events | ➖ | ➖ | ✅ |
| Evaluate JavaScript | ✅ | ✅ | ✅ |
| Navigation policy (allow or block a navigation) | ✅ | ✅ | ✅ |
| JavaScript dialogs: `alert`, `confirm`, `prompt` | ✅ | ✅ | ✅ |
| Context menus | ✅ | ➖ | 🟡 events and answers, no built-in UI |
| Select menus | ✅ | ➖ | 🟡 events only |
| File pickers | ✅ | ➖ | 🟡 events only |
| Date, time, and color pickers | ✅ | ➖ | 🟡 events; commit the value as IME input |
| Permission prompts | ✅ | ➖ | 🟡 events only |
| Keyboard input and IME | ✅ | ✅ (WebKit) | ✅ |
| Clipboard: cut, copy, paste, select all | ✅ | ✅ (WebKit) | 🟡 app-provided clipboard |
| Popups and new windows | 🟡 reported, never opened | 🟡 reported, never opened | ✅ per-request native children on macOS and Linux WebKitGTK |
| Several views under one runtime | ➖ | ➖ | ✅ |
| Offscreen rendering with GPU frame export | ➖ | ➖ | ✅ macOS |
| Servo or the system web view, chosen per view | ➖ | n/a | ✅ macOS and Linux |
| Asynchronous page snapshot | ➖ | ➖ | ✅ [macOS system WebKit](macos-system-webview.md#page-snapshots) |
| Explicit site-data transfer | ➖ | ➖ | ✅ [macOS Rust](#site-data-transfer) |
| Persistent profile directory | ➖ | ➖ | ✅ |

"Events only" means a native Rust app is told about the prompt, but the
`Runtime` has no method to answer it yet.

## Details by capability

### Finished documents

[DocumentLoaded](../concepts/controller.md#finished-documents-in-rust) is a Rust
event. Each supported view reports a confirmed document once. A stopped,
superseded or failed load, an engine error page and a subframe produce no event.

| Desktop system view | What the host can observe |
| --- | --- |
| macOS WKWebView | Finished documents, including site-provided 404 pages. HTTP status requires macOS 27 or later and a matching main-frame navigation response. Otherwise the status is `None`. |
| Linux WebKitGTK on X11 and native Wayland | Finished documents with a main resource and HTTP response, including site-provided 404 pages. |
| Windows WebView2 in child HWND and composition modes | A non-error document with a matching successful navigation. WebView2 can report the same unsuccessful result for a finished 404 and a cancelled 404. Both are omitted. Status is optional on runtimes without the HTTP status interface. |

Servo and iOS do not emit this event. The C and Android event bridges omit it.

### Password autofill

Native Rust apps can call `Runtime::request_password_autofill` on macOS and
Windows. Enable [`system-webview` and `password-autofill`](crates.md#optional-system-view-scripts).

- [macOS system WebKit](macos-system-webview.md#password-autofill) on macOS 27
  or later uses public APIs. The app's deployment target stays unchanged.
- [Windows WebView2](../platforms/desktop.md#choose-a-windows-password-manager)
  requires `WindowsPasswordManager::Host` in child window and composition modes.
  Use a current Evergreen runtime. Recognition needs an isolated execution
  context, `navigation.currentEntry`, `URL.parse()` and `Element.checkVisibility()`.
  Older runtimes can attach a view and still fail recognition.

For [Windows password profiles](../platforms/desktop.md#choose-password-storage-for-a-named-profile),
use `PasswordProfile::request_autofill` in either HWND or DirectComposition
mode. The legacy Runtime call returns `PasswordAutofillError::Unsupported`
on these views, Servo, WebKit automation and WebView2's native manager.

A trusted custom provider can supply existing accounts and manages its
own writes. The built-in Windows vault supports [manual Add, Edit and
Delete](../platforms/desktop.md#manage-accounts-in-the-windows-vault)
without an attached view. It requires verification to list saved accounts
in settings and for each change, including the first Add. The
[Fill preference](../platforms/desktop.md#choose-password-storage-for-a-named-profile)
does not affect account management.

ExplorerKit first requests [Windows Hello verification](https://learn.microsoft.com/en-us/windows/win32/api/userconsentverifierinterop/nf-userconsentverifierinterop-iuserconsentverifierinterop-requestverificationforwindowasync)
for the foreground window. If the verifier is missing, unconfigured or
disabled by policy, ExplorerKit requests [Windows sign-in](https://learn.microsoft.com/en-us/windows/win32/api/wincred/nf-wincred-creduipromptforwindowscredentialsw)
once and checks that the authenticated Windows user matches the app's
user. Cancellation at either prompt ends the operation. A busy verifier,
exhausted retries and unexpected errors also stop the operation.

The vault uses [current-user DPAPI](https://learn.microsoft.com/en-us/windows/win32/api/dpapi/nf-dpapi-cryptprotectdata).
DPAPI alone cannot isolate apps running as the same Windows user.
The built-in format supports up to
4096 encoded bytes per store and origin. Import and sync are unsupported.

### Password save offers

Native Rust apps can register a trusted `PasswordSaveDelegate` per view with
[`system-webview` and `password-autosave`](crates.md#optional-system-view-scripts).

| View | Also requires | What the app can review |
| --- | --- | --- |
| [macOS 27+ system WebKit](macos-system-webview.md#password-save-offers) | `private-api` | A native submission suggestion, independent of password autofill |
| [Windows WebView2](../platforms/desktop.md#review-a-windows-fill) in either presentation mode | `password-autofill` and `WindowsPasswordManager::Host` | Only the account the app supplied for a completed Fill. ExplorerKit never reads credentials typed into the page. |

**Direct-login Save and Update are unsupported on Windows.** A login
cannot populate an empty built-in vault or update an existing password
with either provider. Provider-managed views reject the Runtime save
delegate. The separate `Host` option can review its own completed Fill.
WebView2 manages its own native prompts separately.

WebKit on macOS 27.0.1 required a private input delegate for delivery of its
public submission callback. Private interfaces can change. Other configurations,
including WebKit automation and WebView2's native password manager, return
`PasswordSaveError::Unsupported` for delegate registration.

### Find in page

Desktop Rust apps can [search the current document](../concepts/runtime.md#find-text-in-the-current-document)
with `Runtime::find` on these system views. Enable
[`system-webview` and `find`](crates.md#optional-system-view-scripts).

| View | How ExplorerKit isolates the search |
| --- | --- |
| macOS WKWebView | A named `WKContentWorld` |
| Linux WebKitGTK on standalone X11, mixed X11 and mixed native Wayland | A named script world |
| Windows WebView2 with a child window or composition | An isolated world targeted by its unique execution context ID |

The desktop Rust API stays available in every build. On a valid view, Servo
and built-in hosts without `find` resolve the request with `FindError::Unsupported`.
Mobile and JavaScript bindings do not expose Find. The SDK never falls
back to running the query in the page's script world.

Find searches rendered text in the top-level HTML document. It matches
literal text without regard to case, including words split by inline markup.
It skips hidden or collapsed content and does not expand it. Frames, shadow
trees, form values and other document formats are outside this scope.

Following [HTML Find-in-page](https://html.spec.whatwg.org/multipage/interaction.html#find-in-page),
the SDK distinguishes the active match and scrolls it into view. It keeps
the user's selection intact. The page can observe scrolling and the presence
of an overlay. The query and match ranges stay private. The SDK updates
highlights on steps, scrolling and resizing. Search again after the page
changes its content or layout.

### System user agent

Rust apps can [extend or replace WebKit's user agent](macos-system-webview.md#choose-the-system-user-agent)
with `with_system_user_agent` on `MacOsViewHostOptions` or `IosViewHost`.
On macOS this includes native children and leaves Servo unchanged. On iPad,
appending to WebKit's application name can add a `Mobile` token in desktop
mode. Omit the setting to keep WebKit's native choice for each page.
The React Native and Kotlin bindings expose no user-agent setting.

### Windows WebView2

The standalone Windows Rust host supports loading a URL, attaching in an
app-owned HWND, changing physical bounds, native pointer and text input,
URL, title and top-level loading events, and destroying and recreating the page.
The Runtime routes native close and page alert, confirm and prompt requests.

By default, Win32 directs input to the page's child window.
With [composition](../platforms/desktop.md#draw-over-a-windows-page),
WebView2 paints into a visual and the app routes mouse moves, buttons,
leave and wheel events. WebView2 may create a zero-sized helper window.
Forwarding touch, pen, drag and drop, keyboard and IME events through
this path is unsupported. Accessibility integration is unverified.

In both modes, a focused page can offer
[WebView2 accelerators](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2controller#add_acceleratorkeypressed)
to [your shortcut handler](../platforms/desktop.md#handle-shortcuts-while-a-windows-page-has-focus).
The handler receives the source `WebViewHandle` and a `WindowsAcceleratorKey`
on the initial keydown. Returning `true` consumes the press and its repeats
delivered to that controller. Returning `false` or omitting the handler keeps
WebView2's default behavior.

Attached pages support Back, Forward, Reload and [Stop](#stop-loading).
`HistoryChanged` reports only the current URL at index zero. Use the
`can_go_back` and `can_go_forward` flags on that event or
`NavigationStateChanged` to enable controls. The app chooses where to move
focus when leaving WebView2, so `blur` returns an error.

Delayed navigation decisions cover intercepted HTTP(S) document requests on
WebView2 runtimes with request-source filtering. Each decision holds the
original request, including its method, body and frame target. The initial
app-issued URL load proceeds directly. Back, Forward and Reload can still
raise `NavigationRequested` when they fetch a document. Local documents such as `blob:` can
navigate without a deferrable request. A Windows embedder cannot require
prior approval for every navigation. The host requires `ICoreWebView2_4` to attach
safely. Runtimes with that interface but without the document-source filter
(`ICoreWebView2_22`) warn and continue ordinary browsing. The host denies
new windows and permission grants. Retained detach and reattach and JavaScript
evaluation are unsupported in this host.
See [Windows desktop embedding](../platforms/desktop.md#open-an-ordinary-windows-page-with-webview2).

Use `WindowsWebView2Host::with_download_handler` to receive the original
[DownloadStarting event](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2downloadstartingeventargs)
on the UI thread in either controller mode. Downloads start cancelled with
the native dialog hidden. To ask the user first, take a deferral. Set the
destination and clear cancellation only on acceptance. Complete the deferral
even on decline. Use each event's download operation to track progress,
cancel the transfer and observe its outcome.

Use `runtime.webview(session).website_store(id).create()` for a persistent
WebView2 profile in the host's user data folder. Without a password manager
selection, omitting the ID keeps the existing default profile. An explicit
ID or password manager selection requires WebView2 multiple-profile support.
ExplorerKit checks the profile before navigating and never falls back to the
default.

In either presentation mode, [choosing a password manager](../platforms/desktop.md#choose-a-windows-password-manager)
selects a separate set of profiles. `WebView2`, `Host`, provider-managed
stores and unconfigured stores use separate cookies and site data for
the same store ID. Use the same manager selection and folder when clearing
a named store. Clearing website data leaves the password vault intact.

All manager choices require [WebView2 Profile6](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2profile6#get_ispasswordautosaveenabled).
Attachment fails if ExplorerKit cannot verify the profile or its shared
password autosave setting. With autosave off, WebView2 can still suggest
or fill previously saved passwords. Reserve `Host` profiles for your app's
password manager. ExplorerKit leaves general autofill unchanged.

Call `runtime.clear_website_data(id)` for an idle named profile.
You can clear an ID before its first use. WebView2 opens or initializes
the profile and clears it through the same native operation on every call.
Empty profile metadata can remain.
Close its views first, including unattached roots. Keep pumping Win32 messages
and `runtime.perform_all_updates()` until `try_take()` returns a result, even
with no views open. ExplorerKit keeps the profile busy until completion if
you drop the operation. If shutdown interrupts a clear, its outcome is unknown.
Wait for the previous WebView2 browser process to exit before retrying.

The host asks [WebView2 Profile2](https://learn.microsoft.com/en-us/microsoft-edge/webview2/reference/win32/icorewebview2profile2)
to clear all site data and service worker registrations across the selected
profile's origins. This includes cookies, localStorage, IndexedDB and CacheStorage.
It leaves the profile, passwords, autofill, browsing history and disk cache in
place. A native failure may leave partial changes. The busy check coordinates
ExplorerKit hosts sharing the same folder. The app must coordinate any other
clients of that profile.

### Linux WebKitGTK

An app-created WebKitGTK view can load a URL, draw in an X11 child window,
report URL, title, history, navigation flags, and load events, and receive
native pointer clicks. Back, Forward, and Reload use native WebKitGTK history
and loading. The mouse's back and forward buttons move through the same
history; the page receives no event for them. See
[Stop loading](#stop-loading) for cancellation and the native loading flag.
The app can move or resize the surface and detach or reattach the same page.
Views in the same [website store](../platforms/desktop.md#use-separate-sign-ins-on-linux)
share cookies. Persistent cookies and local storage survive clean restart in
the same environment.
Media may start with sound without a user gesture, as on Servo views. An
input method's composition text appears in the page, which receives
composition events. WebKit draws the scrollbars. Debug builds offer the Web
Inspector from the context menu.
See [Linux X11 setup](../platforms/desktop.md#embed-a-webkitgtk-page-on-linux-x11).

On WebKitGTK 2.40 or later, use `LinuxX11ViewHost::with_download_handler` or
`LinuxViewHost::with_download_handler` to receive the original download on the
GTK thread. This covers default and named stores and their related views.
Connect [decide-destination](https://webkitgtk.org/reference/webkit2gtk/2.42.4/signal.Download.decide-destination.html)
during the callback and return `true` from that signal to choose a destination
or cancel later. ExplorerKit cancels unclaimed downloads and all downloads on
older versions. Track each download separately, even when URLs match. A
`failed` signal is also followed by `finished`.

Choose a new path in a private staging directory. Never pass an existing
file to WebKitGTK. Even with overwriting disabled, a failed download can
remove that file.

With `servo` and `system-webview`, one Runtime and session can own both Servo and
WebKitGTK views. The app chooses the engine at creation. On X11, the window
system delivers click and keyboard input. Runtime focus, blur, and synthetic
input remain unsupported on the X11 WebKitGTK path.

The opt-in [Wayland mixed host](../platforms/desktop.md#composite-webkitgtk-on-native-wayland)
delivers CPU RGBA frames for ordinary WebKitGTK views. The app submits ordered
focus, pointer motion, buttons, wheel events, logical keys, and IME
preedit, commit, and cancel through Runtime. Apps can accept native
children and composite their frames in the same canvas. WebKit GPU export
is unavailable in this mode.

### iOS system WebKit (Rust)

A Rust iOS app can run system `WKWebView`s under `Runtime` with
`IosViewHost`, in `UIView`s the app owns. Enable the `system-webview` feature on
the `explorerkit` dependency. Servo is not built for iOS. A view can load a
URL, report URL, title, history, and load events, go back and forward, take
focus, and evaluate JavaScript. Navigations the page starts wait
for the app to allow or block them, and `alert`, `confirm`, and `prompt` wait
for the app's answer. When the app destroys a view, or the host shuts down,
with a dialog open, the dialog ends: `alert` returns, `confirm` returns
false, and `prompt` returns null. The app can move or
resize the surface and detach or reattach the same page. Surface sizes are
physical pixels; the host divides them by the viewport's scale factor, so
pass the screen's scale. A scale that is not finite and positive is refused.

Views use the data store the app chooses: WebKit's default persistent store,
or a named store on iOS 17 and later. Before iOS 17, a named store is unused
and views use the default store.

Favicons, site-data transfer, snapshots, native automation, forwarded input
events, and managed page-created views are unavailable. The page takes native
UIKit touch and keyboard input. A page's request for a new window is reported
as denied and never opened. File inputs and camera and microphone requests use
WebKit's own UI.

ExplorerKitFFI exposes the same views to C, Objective-C, and Swift on iOS
through `EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW`, as it does the macOS system
web view.

### Site-data transfer

| Operation | Native Rust host | Cargo features |
| --- | --- | --- |
| Select a persistent store per root and inherit it in native popups | macOS system WebKit on systems with named-store support | `system-webview` |
| Select a persistent store, inherit it in native children and [clear its website data](../platforms/desktop.md#use-separate-sign-ins-on-linux) | Linux WebKitGTK on X11 or Wayland | `system-webview` on X11, or with `servo` on either backend |
| Select a persistent profile per root and [clear its website data](#windows-webview2) | Windows WebView2 | `system-webview` |
| Capture from a named WebKit store on macOS 14 or later | `MacOsViewHost` with an attached system view | `system-webview` |
| Initialize the process Servo store | `SurfaceHost` or `MacOsViewHost` with an attached blank Servo view | `servo` |

For per-view selection on macOS, ExplorerKit checks whether WebKit provides
`dataStoreForIdentifier:` at runtime. Native tests on arm64 macOS 27.0.1
verified isolation at the same origin, popup inheritance, and persistence
after restart. Native verification on macOS 14 is still pending.

WebKit capture covers native cookies and committed persistent localStorage
for selected HTTP(S) first-party origins in recognized named stores. See
[explicit site-data transfer](site-data.md) for sharing, sequencing, and
metadata limits.

### Native automation

The experimental `webkit-automation` feature supports native Rust hosts
using **macOS system WebKit** with a compatible patched minidriver. It does not
add automation to Servo, React Native or mobile adapters. See
[setup and ownership](macos-webkit-automation.md).

Validation is limited to arm64 macOS 27.0.1 with system WebKit
22625.1.29.11.28. The adapter uses private WebKit APIs and checks availability
at runtime. The validated helper binary declares a macOS 27.0 minimum. Building
the SDK host for macOS 14 does not make that helper launchable on macOS 14 or
prove automation support on its installed WebKit.

| Operation | Validated behavior or limit |
| --- | --- |
| Existing views | Explicit enrollment and native context mapping without replacing the document; ordinary detach/reattach preserves identity. |
| New views | Host prepares an ordinary attached SDK view for Classic New Window or BiDi `browsingContext.create`; native popup children inherit enrollment. |
| Classic commands | Native script reads, element click, pointer actions, successful release state, screenshots and shared JavaScript dialogs. |
| BiDi | Native context tree and load events; partial support, not full conformance. |
| Local script messages | Host listeners can push ordered strings from an existing enrolled macOS WebKit view to its local Rust consumer. [Usage](macos-webkit-automation.md#receive-script-messages). |
| BiDi script messages | The tested system WebKit did not supply a callable channel argument or deliver `script.message`. |
| BiDi tree reliability | Queries have timed out during new-page startup and after ordinary close on the tested runtime. Waiting for initial load does not eliminate all observed timeouts. |
| Session teardown | Delete Session, stream loss and explicit disconnect preserve existing views; reconnect uses fresh session-local mappings. Explicit Close Window retires its view. |
| Input after a failed batch | A mouse-down followed by an invalid move can leave release without the expected mouse-up. Successful-batch release does not prove recovery from partial failure. |
| BiDi input | The tested system WebKit has no native BiDi input domain. Use the supported Classic commands. |
| Lifecycle events | Top-level `browsingContext.contextCreated` is missing; iframe destruction can report an identity that differs from the tree. |
| Invalid creation | Preparing and retiring a temporary candidate can emit native lifecycle events even though the command fails. |
| Window management | Missing optional native window callbacks can produce success without a layout effect. The SDK does not manage OS windows. |

Native input still depends on view visibility and focus; background input is
not guaranteed. Classic selected-window state is shared by the session, so the
host must coordinate competing workflows. Eligibility is an enumeration policy,
not per-agent authorization or storage isolation. The adapter forwards native
replies/events without repairing the documented engine defects.

### Favicons

- **Native Rust with Servo:** forwards Servo's decoded first frame and pixel
  format through `FaviconChanged`. Discovery and selection stay in Servo
  and work independently of the `favicon` feature.
- **Native Rust with macOS system WebKit:** document-load icons use a private
  WebKit API and work only when that API is available and the build has the
  [`favicon` and `private-api` features](crates.md#optional-system-view-scripts).
  On the tested WebKit version, changing an icon link's `href` or inserting
  another icon link after the page loads does not trigger native discovery.
  PNG, ICO and guarded native SVG-to-PNG pixels are validated. SVG requires an
  available public AppKit reader that exclusively identifies SVG. Ordered
  selection requires public client-world evaluation and a matchable one-shot
  DOM snapshot; unavailable or unmatched metadata uses the documented
  compatibility behavior. Malformed,
  oversized or undecodable images supply no replacement image. Committed
  documents restore retained native history icons or report `None` so the app
  can show its fallback; see the decoding and retention limits in the macOS
  rules below.
- **Android and iOS adapters:** no supported public favicon callback.

See [the macOS event and lifetime rules](macos-system-webview.md#favicons).

### Stop loading

- **Native Rust macOS system WebKit:** `Runtime::stop_loading` submits native
  Stop; `Runtime::system_webview_is_loading` reads the current native loading
  flag. Live detached views and registered children are supported. Both reject
  an uninstantiated view. See [semantics and ordering](macos-system-webview.md#stop-loading).
- **Native Rust Linux WebKitGTK:** the same Runtime calls use native Stop
  and read WebKitGTK's current content-loading flag. The load cycle can finish
  after a cancellation or failure. Both standalone and mixed system views
  support these calls.
- **Native Rust Windows WebView2:** `Runtime::stop_loading` submits Stop on
  an attached page. `Runtime::system_webview_is_loading` tracks top-level
  navigation start and completion events.
- **Servo, including native Rust and Android:** unavailable in published
  Servo 0.6.0. Stop returns an explicit host/backend error before queueing;
  querying system-WebView loading state also returns an error.
- **React Native:** no Stop command or loading query.

Native Rust apps know the backend selected at view creation; use that choice
to select the control. Unsupported calls leave the page unchanged and report an
error, rather than claiming that loading stopped. A WebKit false sample is not
navigation success, cancellation attribution or complete network quiescence.

### Navigation policy

The page asks before following a link or loading a frame (Servo's
`request_navigation`, or `WKNavigationDelegate` on iOS).

- **Android:** Rust records the request and checks the answer. The React
  Native adapter answers for you: it allows the navigation if you have no
  `onShouldStartLoadWithRequest`, if your callback fails, or if it takes
  longer than 5 seconds. This timeout lives in the adapter's JavaScript today.
  Kotlin apps must answer each request themselves.
- **iOS:** each navigation the page starts is asked through
  `onShouldStartLoadWithRequest`, as on the macOS system web view; the app's
  own loads are not. Without the callback, or if it fails, the adapter allows
  the navigation at once. A callback that never answers keeps the navigation
  waiting until the view unmounts. Only `{ url }` is exposed.
- **Native Rust:** answer each `NavigationRequested` event with
  `resolve_navigation_request`. Until you do, the navigation waits.
- **macOS system web view:** like Servo views, each navigation the page
  starts is reported as `NavigationRequested` and waits until you call
  `resolve_navigation_request`. Your app must answer, or its system views do
  not navigate. Unlike Servo, the target of a server redirect is asked, and a
  script `location` change inside a frame is not. Unanswered requests are
  cancelled when the view goes away. See
  [navigation policy](macos-system-webview.md#navigation-policy).
- Test page: `smoke/policy.html`.

### JavaScript dialogs

- **Android:** in React Native without a handler, the adapter shows native
  dialogs. With `onJavaScriptDialog`, your UI answers. If the handler throws,
  the dialog is dismissed. There is no timeout if the handler never answers.
  Kotlin apps answer with `resolveSimpleDialog`.
- **iOS:** with `onJavaScriptDialog`, your UI answers. Without it, the
  adapter answers at once with WebKit's default: alerts complete, `confirm`
  is false and `prompt` is null. There is no timeout: an unanswered dialog
  waits until the view unmounts, which cancels it.
- **Native Rust:** answer with `resolve_simple_dialog`.
- **Native Rust with macOS system WebKit:** the same as Servo views. Every
  system view reports `alert`, `confirm` and `prompt` as
  `SimpleDialogRequested`, and the page waits until you call
  `resolve_simple_dialog`. Your app must answer, or the page stays blocked.
  Views opted into automation share the same pending dialog with the driver.
  See [page dialogs](macos-system-webview.md#page-dialogs).
- Test page: `controls/dialogs.html`.

### Context menus

- **Android:** Rust tracks the menu, validates actions, and applies picks and
  dismissals. In React Native, long-press shows a native menu with Servo's
  actions; you can add items with `onBeforeShowContextMenu` and observe picks
  with `onContextMenuItemSelected`. Kotlin apps show their own menu.
- **iOS:** not supported. The test page may load, but ExplorerKit does not
  handle the menu.
- **Native Rust:** handle `ContextMenuRequested` and answer with
  `resolve_context_menu` or `dismiss_context_menu`.
- Test page: `controls/context-menu-demo.html`.

### Select menus, file pickers, and other pickers

- **Android:** Rust tracks each request and checks answers. The React Native
  adapter shows native UI for `<select>`, the system document picker for file
  inputs, and native pickers for color, date, time, `datetime-local`, month,
  and week inputs; Kotlin apps build their own. Cancelled or unavailable
  pickers are dismissed safely, and unsupported input types fail without
  crashing. There are no React Native hooks for these yet.
- **iOS:** not supported by ExplorerKit. WebKit may show its own UI.
- **Native Rust:** you receive `SelectElementRequested`, `FilePickerRequested`,
  and `InputMethodRequested` events. You can commit a picker value as
  `HostInputEvent::ImeCommit`, but the `Runtime` cannot answer select or file
  requests yet.
- **Native Rust with macOS system WebKit:** a file input shows a modal
  `NSOpenPanel`; your app is not asked. See
  [macOS system web view](macos-system-webview.md#popups-and-new-windows).
- Test pages: `controls/select-elements.html`, `controls/file-input.html`,
  `controls/pickers.html`.

### Permissions

- **Android:** the React Native adapter shows a native prompt; Kotlin apps
  show their own. Rust tracks the request; a replaced or dropped request is
  denied, and answers are checked. There is no React Native hook yet.
- **iOS:** not supported.
- **Native Rust:** you receive `PermissionRequested`, but cannot answer it
  through the `Runtime` yet.
- **Native Rust with macOS system WebKit:** camera and microphone requests get
  WebKit's own prompt; your app is not asked.
- Test page: `controls/permissions.html`.

### Keyboard, IME, and focus

- **Android:** Android's soft keyboard and `InputMethodManager`. The page
  resizes when the keyboard opens. Focus and blur are commands, and focus
  changes are events. There is no custom IME API.
- **iOS:** WebKit and UIKit handle the keyboard. Focus and blur map to the
  web view's first responder.
- **Native Rust:** use `HostInputEvent` for plain keyboard and IME input on
  Servo views. Forward modifiers and physical key codes through the
  [native keyboard event API](../platforms/desktop.md#embed-a-servo-page-in-five-steps).
  The composited Wayland host also accepts IME preedit, commit, and cancel
  through `HostInputEvent`. System views on X11, macOS, Windows, and iOS
  receive keyboard input from the OS.
- Test pages: `smoke/form.html`, `controls/ime-form.html`.

### Clipboard

- **Android:** Android's real `ClipboardManager` instead of Servo's in-process
  fallback. A paste while the app is in the background gets empty text,
  because Android 10 and newer block background clipboard reads.
- **iOS:** WebKit's native editing behavior. ExplorerKit adds nothing.
- **Native Rust:** you provide a `SurfaceClipboard`, or use `MemoryClipboard`.

### Fullscreen, cursor, crash, and errors

- **Android:** fullscreen changes, cursor changes, crashes, and errors are
  events (`onFullscreenChanged`, `onCursorChanged`, `onCrashed`, `onError`).
  Hiding system UI for fullscreen is up to your app.
- **iOS:** a crashed web content process is `onCrashed`, and a load that
  fails is `onError`. Cursor and fullscreen events are not supported.
- Test page: `smoke/error.html` checks load errors. No test page triggers a
  crash.

### Popups and new windows

Servo asks through `request_create_new` when a page calls `window.open` or
opens a `target="_blank"` link.

- **Android:** always denied. `onCreateNewWebViewRequested` reports
  `parentWebViewId`, `parentUrl`, and `policy`. `targetUrl` and
  `windowFeatures` are always null for now, because Servo 0.6 doesn't expose
  them.
- **iOS:** always denied, and reported through `onCreateNewWebViewRequested`
  with WebKit's target URL.
- **Native Rust on macOS Servo:** denied by default. A per-view
  `set_new_webview_handler` can accept each request. The original native child
  becomes an ordinary Runtime handle with independent controls, events,
  lifetime, and exportable GPU frames. It can execute before attachment. See
  [Runtime and views](../concepts/runtime.md#popups-and-new-windows).
- **macOS system web view:** denied by default. A per-view handler can accept
  requests when the host has an attached AppKit destination provider. The
  original WebKit child becomes an ordinary Runtime handle, preserving its
  request, configuration, data store, opener, named target, and origin rules.
  Native close retires that handle; source and child have independent
  lifetimes. The app supplies the child's attached slot synchronously. See
  [system child destinations](macos-system-webview.md#popups-and-new-windows).
- **Linux WebKitGTK:** denied by default. With a per-view creation handler
  and an app-supplied destination, the original related view becomes an
  ordinary Runtime child. Native close retires the child's handle. See
  [Wayland child destinations](../platforms/desktop.md#accept-page-created-webkitgtk-views-on-wayland)
  and [X11 child destinations](../platforms/desktop.md#accept-page-created-webkitgtk-views-on-linux-x11).
- **Other hosts:** Windows and React Native do not expose this native managed
  child presentation.

### JavaScript evaluation

- **Android:** Servo's `WebView::evaluate_javascript`, resolved as tagged
  JSON.
- **iOS:** `WKWebView.evaluateJavaScript`, with the same tagged JSON and
  WebKit's error categories.
- **Native Rust:** `Runtime::evaluate_javascript` on Servo views and native
  system views on macOS and Linux. The Linux host evaluates in the addressed
  WebKitGTK document and emits a tagged JSON result for that view. Keep
  servicing the GTK loop while the request is pending.

See [React Native](../platforms/react-native.md#evaluating-javascript) and
[macOS system web view](macos-system-webview.md#evaluating-javascript).

### Packaging

The packed `react-native-explorerkit` archive contains the Android AAR
(`arm64-v8a` and `x86_64`) and the iOS `system-webview` `ExplorerKitFFI.xcframework`. App
builds run no Cargo and download nothing. It is not published to npm yet, and
there is no automatic CI or release process yet; the one workflow, for the
Apple frameworks, is started by hand.

## Not supported yet

| Capability | Notes |
| --- | --- |
| Messaging between web pages and native code | Needs an explicit bridge and a security model first |
| Preload and user scripts | Needs per-view script ordering and a security policy |
| `injectJavaScript` from `react-native-webview` | Different from on-demand evaluation |
| Custom URL schemes and app asset loading | Useful for offline content |
| Auth hooks and resource interception | Important for enterprise and proxy setups |
| Accessibility | Needed for production use |
| Bluetooth device selection, media session, screenshots | Lower priority |
| Windows shared textures and Linux dma-buf export | Separate platform work |

## About the terms

Servo calls file pickers, select menus, context menus, and dialogs **embedder
controls** (see `components/shared/embedder/embedder_controls.rs` upstream).
Other capabilities, such as navigation policy, JavaScript evaluation, popups,
and fullscreen, come from Servo's `WebViewDelegate`. This page lists both,
because apps care about the capability, not where Servo defines it.

A test page that loads proves only that it loads. It is not a support claim.
These claims describe Servo `0.6.0`. See [Dependencies](dependencies.md).
