# Runtime, views, and the engine

This page explains how ExplorerKit runs Servo: one engine per process, a
`Runtime` that owns your web views, and the rules for threads, profiles,
popups, and shutdown.

## The short version

- Servo runs **once per process**, on **one UI thread**. ExplorerKit starts it
  the first time you need it and keeps it alive.
- A **`Runtime`** owns your web views and routes commands and events to the
  right one. Your app owns layout, selection, and presentation.
- A **web view** (`WebViewHandle`) is one browsing context: a page, its
  history, and its pending prompts. It can exist without a surface.
- **Shutdown is final.** Servo cannot restart in the same process.

## One engine per process

The first successful Servo start keeps one engine on a long-lived UI thread.
Servo's handle cannot move between threads, so ExplorerKit never moves the
engine and never restarts it after that thread exits. Web views and surfaces
live shorter lives and come and go independently.

The host keeps its engine connection even when no views exist. Closing views
or dropping a host leaves the engine running for reuse. An explicit
`Runtime::shutdown()` requests final shutdown. It runs synchronously and can
block inside Servo. See
[closing views and shutting down](surfaces.md#closing-views-and-shutting-down).

Servo owns its own internals: IPC, networking, storage, and engine
coordination. ExplorerKit does not reach into them.

## Runtime, sessions, and web views

```rust
let mut runtime = Runtime::new(host);
let session = runtime.create_session();
let view = runtime.create_webview(session)?;
```

- The `Runtime` manages which views exist and routes each handle to its view.
- A `SessionHandle` groups views logically. It does **not** separate storage:
  Servo views share one process store. A system view uses its host default or a supported named store.
- Each Servo view has its own `WebView`, delegate, controller state, pending
  prompts, event queue, and render target.

Your app decides which view is selected, where each one appears, and how they
are presented. The runtime never models tabs or windows.

## Find text in the current document

For built-in desktop system views, [enable `find` alongside `system-webview`](../reference/crates.md#optional-system-view-scripts).
Your app owns the Find field, keyboard shortcuts, focus, and choice of view.
Submit each action as it happens. You can issue a second action while the
first is pending. Keep pumping the native event loop while awaiting results.

```rust
use explorerkit::FindAction;

let first = runtime.find(view, FindAction::Search("orchid".into()))?;
let next = runtime.find(view, FindAction::Next)?;
drop(first);
let result = next.await?;
```

If the page has three matches, this returns
`FindOutcome::Matches { current: 2, total: 3 }`. Search starts at the first
match. Next and Previous wrap in document order. An absent query returns
`NoMatches`, including on subsequent steps. A step without a session returns
`FindError::NoSession`.

Send `FindAction::Clear` to the old view on dismissal or before a switch.
An empty search also clears Find. Dropping a request discards only its
result, so the field can close immediately. Clear and replacement invalidate
earlier results and cancel unsent work. One scroll and highlight already
sent to the renderer can finish on the original document. Cleanup removes
the old highlights before `Cleared` or a replacement result. It leaves the
scroll position alone. A reload creates a new document even at the same URL.

Handle `FindError::Invalidated` by discarding the result. A missing document,
unsupported operation, or execution failure is distinct from zero matches.
See [Find in page](../reference/capabilities.md#find-in-page) for supported
views and searchable content.

## Choose a store for a root view

An app can pass a persistent `WebsiteStoreId` when creating a root. The engine
and the store are independent choices. On a macOS host, for example:

```rust
let store = WebsiteStoreId::try_from(saved_bytes)?;
let view = runtime.webview(session)
    .options(MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView))
    .website_store(store)
    .create()?;
```

Omit `.options(...)` to use the host's ordinary engine. Omit `.website_store(...)`
to use that engine's existing default store. An explicitly requested store
stays bound to the view and its native popups. Unsupported selections return
`RuntimeError::Host` with `site_data_error_kind() == Some(SiteDataErrorKind::Unavailable)`.
Views using the same ID share persistent site data within their native store namespace.

## Clear a named website store

On a [supported host](../reference/capabilities.md#site-data-transfer), you can
clear a named store before creating any views. The host opens or initializes
the store, so empty store metadata may remain even for a new ID.

Close every root and native child using the store, then call
`let mut clear = runtime.clear_website_data(store)?;`. Continue calling
`runtime.perform_all_updates()?` on the host thread. Poll `clear.try_take()`
until it returns `Some(result)` and check that result before reopening the store.

The operation clears cookies and localStorage for all sites in the named store.
Additional categories depend on the native host.
It leaves the store available for reuse. The default store has no selectable ID.
An unsupported host returns `Unavailable`. Only `Some(Ok(()))` confirms success.
A live view or a clear in progress returns `Busy`. Cancelling or dropping the
operation cannot undo a submitted clear. A failed operation can report
`MayHaveChanged`.

## Profiles and persistent storage

Native Rust hosts can choose where Servo keeps cookies, logins, HSTS data, and
web storage:

```rust
let options = SurfaceHostOptions::new(waker, clipboard)
    .with_config_directory("/path/to/profile");
```

Set it before Servo first starts. ExplorerKit passes it straight to Servo's
`Opts::config_dir`, so Servo owns the files and their format. The directory is
process-wide. Once the engine is running, it only accepts the same directory.
To switch profiles, start a new process.

[Explicit site-data initialization](../reference/site-data.md) writes into
that same process-wide Servo store. Existing views can observe those writes.

## Threads

Call ExplorerKit from the thread that owns the engine, usually your UI thread.
ExplorerKitFFI checks this and rejects calls from other
threads. On Android, the host runs updates on the UI thread from
`Choreographer` frames. The one exception is `GpuFrameCompletion`, which you
may send to another thread.

## Web view lifetime on Servo-backed hosts

A web view's identity (its controller) and its surface have separate
lifetimes:

1. A controller can exist before its surface is ready.
2. For app-created views, navigation and commands sent before the first
   surface exists wait in Rust until it is attached. An adopted native child
   already has a running document and accepts commands before attachment.
3. Detaching a surface removes the render target, but does not invalidate the
   controller.
4. Disposing the host invalidates the controller. Later commands fail with an
   explicit error instead of acting on a recycled object.

This is why Android and React Native views can be recycled or resized without
losing the page.

## Popups and new windows

When a page needs a new browsing context, Servo asks the embedder through
`WebViewDelegate::request_create_new`; macOS system views and Linux WebKitGTK
views use their engine's native creation callback. Creation is denied unless the source
view has a handler installed with `Runtime::set_new_webview_handler`:

```rust
runtime.set_new_webview_handler(view, Some(std::rc::Rc::new(|_request| {
    // This example accepts every request from this view.
    NewWebViewDecision::Create
})))?;
```

The handler returns `NewWebViewDecision::Deny` or `Create` synchronously on
the owning thread. It receives a `NewWebViewRequest` with the actual source
handle, a unique opaque request ID, and the source URL when known. Servo does
not supply the destination URL or window features; those fields remain
`None`. The handler cannot infer a user click or destination from this
metadata. WebKit supplies its native target URL and window features when
available. Do not call back into the Runtime or wait for UI inside it.

`NewWebViewRequest::wants_popup` preserves the engine's computed popup
preference: `Some(true)` or `Some(false)` when known, and `None` when unavailable.
False does not promise a tab. The app chooses presentation. The same value
reaches the destination provider and `PopupRequested` / `PopupCreated` receipts;
JSON encodes it as `wantsPopup: true`, `false`, or `null`. Existing
`window_features` geometry metadata is unchanged. Servo's current public
delegate supplies no preference, so it remains `None`, as it does for a macOS
system web view built without `private-api`. See the
[macOS source and compatibility limits](../reference/macos-system-webview.md#popups-and-new-windows).

On `Create`, ExplorerKit retains the original native child and registers an
ordinary `WebViewHandle` in the source's session. It preserves the engine's native
POST, `about:blank`, opener, named-window, and `noopener` behavior. It does not
recreate the page by loading its URL.

| Receipt | Meaning |
| --- | --- |
| `PopupRequested` | Creation was denied; this is information, not a pending question. |
| `PopupCreated` | The child is registered. `ExplorerKitEvent::created_webview` contains its handle; `webview` identifies the immediate source. |
| `PopupCreationFailed` | The handler accepted, but preparation failed before registration. |

Each receipt carries the attempt's `request_id`. The creation receipt remains
available even if its source closes before you drain events. Subsequent
events use the child's own handle, with no managed-child ID in the envelope.
Use that handle for the existing navigation, evaluation, input, prompt, and
surface methods. Answers to prompts must target the view that asked. See
[evaluation lifetime](controller.md#javascript-evaluation-results) for result
identity and navigation behavior.

A Servo child can execute before your app attaches a surface. Your app chooses
its layout slot later; see [attaching and detaching](surfaces.md#attaching-and-detaching).
A system child needs an attached app-owned destination during the native
callback; see [system child destinations](../reference/macos-system-webview.md#popups-and-new-windows).
Source and child have independent lifetimes. Closing either leaves the
other's document, history, and pending work intact. Source lineage records
IDs only and does not keep its document alive.

A child initially copies its source's handler. Changing or removing a
handler affects only the addressed view, including for nested requests.
`None` denies future requests. `set_popup_policy(DefaultDeny)` also clears the
handler; `ManagedChild` is rejected on this registered route. Standalone
lower-level embedders retain their legacy managed-child policy. Existing
managed-child surface methods remain aliases for registered children and
resolve even after the originating source closes; new callers use the child
handle directly.

See [platform support](../reference/capabilities.md#popups-and-new-windows)
before enabling this handler. Unsupported hosts return an error.
Navigation allow/deny for normal links is a separate request
(`request_navigation`), and `load_web_resource` is HTTP(S) resource
interception.

## Native macOS: Servo or system WebKit per view

On macOS, a native Rust host can use `MacOsViewHost` and pick an engine for
each view when it creates it: `Servo`, or `SystemWebView` (a `WKWebView`
that ExplorerKit creates). The runtime still owns every
view's lifetime, and your app still owns the window, layout, and selection.
The two engines use separate stores. See the
[macOS system web view guide](../reference/macos-system-webview.md).

On Linux, `LinuxViewHost` makes the same choice per view between Servo and
WebKitGTK. See
[Use Servo and WebKitGTK in one Linux runtime](../platforms/desktop.md#use-servo-and-webkitgtk-in-one-linux-runtime).

## Failure and recovery

A failed navigation, a JavaScript error or an app deadline does not establish
that a renderer or the shared engine has failed. `Crashed` reports an observed
native failure for the event's view: a pipeline panic on Servo, or content-process
termination on macOS and iOS system views. It does not invalidate the view handle or
identify every view sharing the affected native process. Keep draining events
even when an update returns an error, and assess each view independently.

ExplorerKit retains Servo's in-process, hard-fail defaults. Some failures
terminate the app before any callback or evaluation result can arrive. There
is no general containment or engine restart guarantee. Creating another
`Runtime` can reuse a healthy retained engine; it cannot rebuild a failed one.
Do not call `shutdown()` to recover: shutdown permanently prevents Servo
initialization in that process.

While the host remains responsive, your app can use the existing `reload` or
destroy/create methods with the same backend and storage selection. This is
an attempt, not a recovery guarantee. Cancel your own waiters before destroying
a view, retain native parents and complete outstanding GPU work through
successful teardown, and track replacements with a new app generation and
handle. Keep ownership of a newly created handle if attaching or loading it
fails. Registered children have independent lifetimes and must be managed
individually. A new document does not restore its previous DOM, history or
generated content; those restoration decisions belong to your app.

The [evaluation contract](controller.md#javascript-evaluation-results) describes
pending-result settlement and destruction. Platform notification support is
listed in [capabilities](../reference/capabilities.md#fullscreen-cursor-crash-and-errors).

## Related

- [Surfaces](surfaces.md): drawing, attaching, multiple views, and shutdown.
- [Commands, events, and page prompts](controller.md): how apps control views.
