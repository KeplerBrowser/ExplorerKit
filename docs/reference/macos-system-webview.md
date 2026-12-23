# macOS system web view

On macOS, a native Rust app can choose, per view, whether a page runs in
**Servo** or in the **system WebKit** (`WKWebView`). This is useful as a
fallback for sites Servo can't handle yet. This page covers how to create
system views, what they support, and the exact rules for evaluating JavaScript
in them.

It applies to native Rust apps only. The React Native macOS adapter always
uses Servo, and Windows has no equivalent.

## Set up

Cargo features are build-time flags. Choose which engines your macOS native
Rust app includes, then use `explorerkit::webview::macos::MacOsViewHost` as
your host:

| Dependency features | Engines included |
| --- | --- |
| `servo` | Servo |
| `system-webview` | System WebKit integration, without Servo |
| `webkit-automation` | System WebKit with opt-in native automation, without Servo |
| `servo, system-webview` | Both |

The default build provides the portable types and runtime without an engine.
Its one feature, `private-api`, allows the popup hint. Find, favicon
discovery, password autofill and password save offers each require a [separate opt-in](crates.md#optional-system-view-scripts).
WebKit itself comes from macOS. Cargo features add together:
another dependency enabling Servo brings it into the same build. Check the
actual app's dependency graph rather than a workspace build that also selects
Servo-backed Android or React Native hosts. For the names these features
replace, see [Rust engine features](crates.md#rust-engine-features).

The following example requires both engines:

```rust
use explorerkit::webview::macos::{
    MacOsViewHost, MacOsViewHostOptions, MacOsWebViewKind, MacOsWebViewOptions,
    WebKitDataStoreIdentifier,
};

let host = MacOsViewHost::new(
    surfaces, // implements SurfaceDelegate and AppKitViewDelegate
    MacOsViewHostOptions::new(surface_host_options, WebKitDataStoreIdentifier(store_id)),
);
let mut runtime = Runtime::new(host);
let session = runtime.create_session();

let servo_view = runtime.create_webview_with_options(
    session,
    MacOsWebViewOptions::new(MacOsWebViewKind::Servo),
)?;
let system_view = runtime.create_webview_with_options(
    session,
    MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView),
)?;
```

Your delegate's `appkit_parent` returns the live AppKit parent view for a
slot. ExplorerKit creates the system view inside it and never takes ownership of
your window.

Both engine-kind variants and the host's constructor stay the same across these
builds. `MacOsWebViewOptions::default()` and `Runtime::create_webview` still
select Servo. In a WebKit-only build, explicitly select `SystemWebView` as
above. Selecting an engine omitted from the build returns a `HostError` through
the Runtime error path; it never switches to another engine.

Call `explorerkit::webview::macos::compiled_engines()` to get the kinds this
facade build can select, in Servo-then-SystemWebView order. It returns a static
slice and can be called before creating an application, host or runtime.
It does not start an engine or check its health. `SystemWebView` means the
WebKit integration is compiled; macOS still supplies WebKit. The list does not
inventory libraries pulled in by other dependencies or promise every capability
on every listed engine. The macOS host module, including this query, is absent
from the no-engine portable build.

Shared delegate code can keep its `SurfaceFrame` and macOS GPU resource type
signatures in a WebKit-only build. System views do not emit those frames or
gain offscreen rendering. The Servo-specific `SurfaceHost` and crypto-provider
helpers still require `servo`; code using them must keep that feature or adapt
its explicit backend choice. `SurfaceHostOptions::with_config_directory` only
configures Servo, while `WebKitDataStore` only configures WebKit.

An app can forward its own build flags to `explorerkit/servo` and
`explorerkit/system-webview`. Dependency flags do not automatically become
`cfg(feature = "…")` flags in the app. The React Native macOS framework is
built with `servo` only; these choices apply to the native Rust facade.

## Choose the system user agent

Set the user agent once on the host options, before creating the runtime.
Omit the setting or pass `UserAgent::default()` to keep WebKit's default.

```rust
use explorerkit::webview::UserAgent;

let options = MacOsViewHostOptions::new(surface_host_options, WebKitDataStore::Default)
    .with_system_user_agent(UserAgent::default().append("Example/1.0"));
```

With the default base, `append` extends WebKit's application name before it
creates the view. To supply the whole string, use
`UserAgent::custom("Example/1.0")`. Further calls to `append` add each nonempty
suffix in order with a space between parts. A blank custom base or a control
character causes attachment to fail before navigation.

WebKit sends the configured value on the first ordinary page request, including
a load queued before attachment. Native children keep the opener's user agent
and website store. Servo views in the same runtime keep their own default.
The app chooses the product names and versions. See
[HTTP User-Agent](https://www.rfc-editor.org/rfc/rfc9110#section-10.1.5),
[Fetch request defaults](https://fetch.spec.whatwg.org/#http-network-or-cache-fetch)
and [navigator.userAgent](https://html.spec.whatwg.org/multipage/system-state.html#dom-navigator-useragent).

## How system views behave

- **Ownership.** A system view is a child `WKWebView` that ExplorerKit creates
  and owns. The `Runtime` owns every view's lifetime. Your app still owns the
  window, the layout slot, the chrome, and which engine to pick.
  A both-engine build can place Servo and system views together in that layout.
  ExplorerKit does not manage a pool of interchangeable browser processes:
  Servo owns its engine execution, and WebKit manages its native processes.
- **Commands and events.** Load, reload, stop, back, forward, and focus work. The
  view reports URL, load status, load error, title, history, crash, and
  navigation-state events (whether it can go back or forward). See
  [load status, title, and history](#load-status-title-and-history). Page
  navigations wait for your answer, as on Servo views; see
  [navigation policy](#navigation-policy).
- **Input.** AppKit delivers input straight to the view. ExplorerKit rejects
  `HostInputEvent`s forwarded to a system view. The first click into an
  inactive window reaches the page. Cmd-key shortcuts go to your app's menu,
  not the page. The mouse back and forward buttons go back and forward in the
  view's history; the page receives no event for them. Other extra mouse
  buttons reach the page as WebKit reports them: a middle click arrives as
  button 1 with `auxclick`, not as a click. A drag over the view shows the
  drag operation WebKit answers, including none.
- **Page settings.** Media, audible media included, may play without a user
  gesture. Elements may enter fullscreen. Tab also moves focus to links.
  Swipe gestures do not navigate history; link previews are on. Debug builds
  let Safari's Web Inspector attach. The base system view injects no scripts.
- **Defaults.** WebKit applies its own defaults for permissions. New windows are denied unless explicitly enabled as described
  below. Downloads are denied: ExplorerKit cancels a navigation that WebKit
  would turn into a download.
- **Automation.** Hosts can opt ordinary views into the experimental
  [native WebDriver connection](macos-webkit-automation.md). The driver
  shares each view's pending page dialog with the app. The host owns
  eligibility, helper processes and presentation.
- **Storage.** System views default to the host's `WebKitDataStore`.
  `WebKitDataStore::Default` is WebKit's default persistent store, which every
  WebKit view in the app shares, a plain `WKWebView` included. Site-data
  transfer is unavailable for it because WebKit gives it no identifier.
  `WebKitDataStore::Identified` names the app's own store. A root can select
  its own store with
  `runtime.webview(session).options(options).website_store(id).create()`.
  Reuse the identifier to keep cookies, local storage, and IndexedDB across launches. Servo and WebKit use separate stores. Apps can use
  [explicit site-data transfer](site-data.md) for selected cookies and
  localStorage.
- **Detach and reattach.** The view sits in an ExplorerKit-owned container
  view. Detaching removes the container from your view but keeps the browser
  alive. Reattaching can move the same container under a different live
  parent. Destroying a view, or dropping the host normally, removes system
  views before your parent view's services are released.

## Load status, title, and history

ExplorerKit installs its own `WKNavigationDelegate` and title observer on each
system view, root and child, before its first navigation. The three load-status rows follow the
iOS adapter's mapping of the same WebKit callbacks; the iOS adapter has no
counterpart for the error and crash rows.

| WebKit callback | Event |
| --- | --- |
| `didStartProvisionalNavigation` | `LoadStatusChanged { Started }` |
| `didCommitNavigation` | `LoadStatusChanged { HeadParsed }`, then the commit's favicon event if enabled |
| `didFinishNavigation` | [`DocumentLoaded`](../concepts/controller.md#finished-documents-in-rust) for confirmed desktop documents in Rust, then `LoadStatusChanged { Complete }` |
| `didFailProvisionalNavigation` | `Error { url, code, message }` |
| `webViewWebContentProcessDidTerminate` | `Crashed` |
| `title` change | `PageTitleChanged`; an empty title is `None` |

`Error` carries the failing URL when WebKit supplies one, WebKit's native
error code, and a message that starts with the error domain, such as
`NSURLErrorDomain -1003: …`. Codes are only meaningful with their domain.
Cancellations are not errors: a load that Stop or a newer navigation cancels
(`NSURLErrorDomain` -999), or one interrupted because ExplorerKit declined a
response it would download (`WebKitErrorDomain` 102), reports no `Error`. A
failure after commit (`didFailNavigation`) reports no error event either; the
committed document stays current.

A failed or cancelled provisional load ends without `Complete`. ExplorerKit
does not synthesize one. To know whether a view is loading, read
[its current loading state](#stop-loading), not the last `LoadStatusChanged`.

After each navigation callback above except process termination, and after
each URL, loading, `canGoBack` or `canGoForward` notification, ExplorerKit
reads WebKit's back-forward list and queues `HistoryChanged` when it differs
from the last reading. A fresh view's empty reading at attach is not
reported. Entries are the back list, the current item, and the forward list,
in order; `current` indexes the current item. A same-document change such as
`pushState` is reported through the URL notification. One that changes none
of those values, such as `pushState` to the same URL, reports no
`HistoryChanged`. `NavigationStateChanged` still follows the same native
flags.

## Navigation policy

System views ask your app about navigations the page starts, as Servo views
do. Your app must answer each `NavigationRequested` event with
`resolve_navigation_request`, or its system views do not navigate. There is
no timer and no opt-in.

```rust
for event in runtime.drain_events() {
    if let HostEvent::NavigationRequested { navigation_id, url } = &event.event {
        let allow = !url.starts_with("https://blocked.example/");
        runtime.resolve_navigation_request(event.webview, navigation_id, allow)?;
    }
}
```

Asked:

- a link click, a form submission, or a script changing `location`, in the
  main frame;
- a link click or form submission in a frame;
- a same-document fragment link click;
- the target of a server redirect, after any navigation. Public WebKit API
  cannot tell a redirect from a new navigation, so the redirected URL is asked
  even when the app started the load; Servo does not ask about redirects;
- a popup's first load, on the popup's own view;
- WebDriver navigate and refresh on [automation views](macos-webkit-automation.md).

Not asked:

- your app's own `load_url` and `reload`, including the first load at attach
  and loads queued before attach. ExplorerKit records each one and matches
  WebKit's request by URL; a reload of a POST result also matches. A
  mismatch is asked;
- back and forward, from your app or from the page, including back or
  forward to a POST result;
- a navigation that opens a new window, which the popup policy decides;
- a frame's first load. WebKit reports a frame's first load and a script
  changing a frame's `location` the same way, so a script `location` change in
  a frame is not asked, unlike on Servo views.

Downloads are still cancelled without asking.

Each request id names its view and the view's native generation, so ids never
collide between views or after a view's native WebKit view is replaced. An
answer for an id that is not pending on that view, including a second answer,
returns the same error as Servo and changes nothing.

A request that is never answered is cancelled when its view is destroyed or
replaced, when a popup closes, or when the host shuts down, as ExplorerKit's
Servo path denies a gone view's requests. Requests still waiting in the
event queue are withdrawn then, so your app never receives an id it cannot
answer. When the web content process ends, pending requests are allowed
instead, as WebKit does for a request nobody handles; the page is gone
either way.

## Page dialogs

System views ask your app about `alert`, `confirm` and `prompt` the same way
Servo views do. Each one is reported as `SimpleDialogRequested` and the page
waits until your app calls `resolve_simple_dialog`. There is no timer and no
native fallback UI: a page whose dialog nobody answers stays blocked.

```rust
for event in runtime.drain_events() {
    if let HostEvent::SimpleDialogRequested { dialog_id, kind, message, default_value } = &event.event {
        // Show your own UI, then answer. A prompt's value defaults to the
        // current text when you accept without one.
        runtime.resolve_simple_dialog(event.webview, dialog_id, true, None)?;
    }
}
```

Answers follow Servo's: `confirmed` accepts an alert, confirm or prompt, and a
prompt value is used only for a prompt (it is ignored for an alert or
confirm). Your own answer reports no `SimpleDialogDismissed`. An answer for an
id that is not pending on that view, including a second answer, returns the
same error as Servo and changes nothing.

WebKit shows one dialog per page at a time. As before this change, a new
dialog arriving while one is still pending retires the first with the answer
below.

A dialog that is never answered gets the answers ExplorerKit's Servo path gives
a gone view's dialog when its view is destroyed or replaced, a popup closes,
the host shuts down or the web content process ends: an alert is
acknowledged, and a confirm or prompt is cancelled. Exactly one
`SimpleDialogDismissed` follows for a request your app has already received;
a request still waiting in the event queue is withdrawn instead, so your app
never sees an id it cannot answer.

## Control inactive scheduling

A native Rust host can select the public WebKit inactive scheduling policy
when creating a system view on macOS 14 or later.

```rust
use explorerkit::webview::macos::{
    MacOsWebViewKind, MacOsWebViewOptions, WebKitInactiveSchedulingPolicy,
};

let view = runtime.create_webview_with_options(
    session,
    MacOsWebViewOptions::new(MacOsWebViewKind::SystemWebView)
        .with_webkit_inactive_scheduling_policy(WebKitInactiveSchedulingPolicy::Suspend),
)?;
```

ExplorerKit sets
[WebKit's `WKPreferences.inactiveSchedulingPolicy`](https://developer.apple.com/documentation/webkit/wkpreferences/inactiveschedulingpolicy-swift.property)
on the root configuration before the native view is created. WebKit gives its
native popups the originating view's configuration. The modes `None`,
`Throttle`, and `Suspend` map to WebKit's public values. Omitting the builder
uses WebKit's default, which Apple documents as Suspend. Explicit `None`
selects WebKit's None mode and leaves other WebKit timer rules in effect.
Explicit options return a host error at creation for Servo or on macOS versions
earlier than 14. The option belongs to the macOS WebKit adapter.

Your app chooses which views to present and retain. Call
`Runtime::detach_surface` to remove presentation and keep the live view, then
`Runtime::attach_surface_with_viewport` with the same handle to present it
again. Call `Runtime::destroy_webview` to close the view and release its
document. WebKit applies the policy when it considers the view inactive and
outside a window. Page loads, media playback, capture, and other interactive
activity can keep a view active. WebKit chooses when eligible work slows or
stops. The policy gives the host no acknowledgement of a stopped page or process. Surface events report attachment, and an engine crash
can invalidate the retained document.

If you construct `MacOsWebViewOptions` with a Rust struct literal, provide
`webkit_inactive_scheduling_policy: None` to retain the native default or use
`MacOsWebViewOptions::new(kind)` with the builders you need.

## Stop loading

`Runtime::stop_loading(view)` calls `WKWebView.stopLoading`. Success means the native call returned; observe
`Runtime::system_webview_is_loading(view)` on later owning-thread turns to
read the current native content-loading flag. A false sample does not identify
a navigation, cancellation cause or successful load, or prove that every page
request, script or timer stopped. The query does not pump the event loop.

```rust
runtime.stop_loading(view)?;
// After processing commands and events on a later owning-thread turn:
let loading = runtime.system_webview_is_loading(view)?;
```

For a streamed page, Stop retains the committed partial document, native view
and native history. A provisional or redirecting load can leave the previous
committed page. ExplorerKit does not change history or recreate the view.
Detached views with a retained native object work; an idle Stop is harmless.
Both calls reject a view whose native object has not been created. Stop is
never queued for later attachment and does not cancel a deferred initial URL.
Registered children use their own handles and remain independent of siblings.

Use the app's existing backend selection to discover support; see
[Stop loading support](capabilities.md#stop-loading). The app owns the Reload/Stop control and user intent. Read native state
after processing commands/events, and discard a sample after another command.
Old uncorrelated load-complete events must not override that state or settle a
new navigation waiter. A new load may not yet have entered native loading when
sampled: false is only the current flag. Attributed navigation outcomes remain
unavailable through these calls.

Stop does not synthesize completion, failure or crash events, or cancel pending
JavaScript evaluations. Actual commit, close and process-termination callbacks
retain their existing behavior. Ordinary load failure can also make loading
false; this is not an attributed cancellation-complete notification.

## Page snapshots

Call `runtime.snapshot_system_webview(view, 960)` on the AppKit main thread
with a live WebKit view attached to a window. The returned request resolves to
owned, top-down, straight sRGB RGBA8 pixels. The width is in physical pixels
and the height follows the viewport aspect ratio. Await the request or call
`try_recv` while the app continues running its event loop.

ExplorerKit uses WebKit's public `WKWebView.takeSnapshot` API to snapshot the
page viewport without the app's overlays. WebKit may omit some accelerated
content. A busy or hung WebContent process can delay completion. Dropping
the request discards any result. The app owns capture timing, caching, image
age, and storage. A result can arrive after the view navigates or detaches.

## Popups and new windows

Install a destination provider on `MacOsViewHostOptions` with
`with_new_webview_destination_handler`, then enable the source's
[per-view creation handler](../concepts/runtime.md#popups-and-new-windows).
Enabling a system handler without a provider returns an error.

The provider receives the same `NewWebViewRequest` after the source handler
returns `Create`. Return `AppKitNewWebViewDestination::new(surface, viewport,
parent)`, where `parent` is an `Rc<dyn HasWindowHandle>` retaining a live AppKit
view in a window. The viewport must have nonzero dimensions and a finite,
positive scale. ExplorerKit mounts its container there and reports
`PopupCreated`, then `SurfaceAttached`, using the new ordinary Runtime handle.
The app owns the slot, window, layout, and selection.

On SystemWebView, `wants_popup` comes from WebKit's private
`WKWindowFeatures._wantsPopup` computed preference, guarded at runtime with
`respondsToSelector:`. An unavailable selector, or a build without
`private-api`, yields `None`; a known false stays `Some(false)`. This is distinct from WebKit's explicit `_popup` token.
Private API can change or disappear with an OS update; the availability guard
does not make it public API. This
mapping covers only this macOS backend and does not choose presentation.

Both callbacks run synchronously on AppKit's thread. The provider may mount a
slot using independently retained native parents and placement data. Neither
callback may reenter Runtime or GUI state, wait for rendering, or run a nested
event loop. Return an error to abandon a provisional destination; creation is
then denied and `PopupCreationFailed` reports the failure.

ExplorerKit builds with WebKit's original configuration and returns the native
child directly. WebKit performs its original navigation, including POST and
redirects, and preserves its data store, opener, named-target, messaging, and
origin rules. ExplorerKit does not replay the URL or choose a different store.
Use the child's ordinary handle for navigation, evaluation and surface controls.
A child copies its source's handler; later policy changes are per view.

The source may be detached when it requests a child, but the new destination
must already be attached. Detaching either view preserves its document and
callbacks. Closing the source or child leaves the other alive. A browser
`webViewDidClose` callback retires exactly that handle and emits `Closed` once;
the next Runtime update releases its native owner, including when no live
views remain. Keep pumping AppKit and Runtime during cleanup.

ExplorerKit installs its own UI delegate before the first navigation and on
each child. It handles creation, close, [page dialogs](#page-dialogs), file
inputs and media capture. A file input shows a modal `NSOpenPanel` that
honours the input's multiple and directory choices; cancelling chooses
nothing. Camera and microphone requests get WebKit's own prompt. Your app is
not asked about either yet. ExplorerKit also owns the navigation callbacks
(see [load status, title, and history](#load-status-title-and-history)).
Favicon loading uses its separate delegate and keeps the same behavior below.

## Favicons

WebKit supplies standard favicon candidates and loads their image data in the
view's own browser context. ExplorerKit sends owned first-image straight RGBA8
pixels through `HostEvent::FaviconChanged`. Match the event's view handle to the
view whose icon you display. Touch icons are ignored; ExplorerKit adds no
downloader, animation playback, public candidate list, or app icon cache.

The adapter uses WebKit's private icon-loading delegate alongside ExplorerKit's
navigation and UI delegates. If the private selector is unavailable, or the
build leaves out `favicon` or `private-api`, the view continues working and emits no
favicon events. See
[capability limits](capabilities.md#favicons) before depending on this behavior.

For each committed document, the first standard icon decision starts one
internal query in WebKit's public client content world for DOM order, type,
media and sizes. Icon loading waits for that query. For candidates matching the snapshot, media must match the captured
environment. A valid unsupported declared MIME type is declined; missing,
empty or invalid hints are tried. The decoder checks the actual data, so a supported hint cannot make malformed data usable.

Among matching candidates, prefer the highest usable short-edge bitmap
resolution, capped by the largest usable finite declared size unless `any` is
present. Missing or invalid sizes use the decoded dimensions. `any` uses the
actual rasterized dimensions, not an infinite preference. Equal preferences use
the last declaration in the collected DOM order, following
[HTML's icon selection rule](https://html.spec.whatwg.org/multipage/links.html#rel-icon).
The resolution score is ExplorerKit's choice for a generic pixel payload; the
app still chooses its display size. Identical declarations share the last
matching position; a better-resolution duplicate can improve the result.

A usable lower preference can arrive while a better one is pending. Failure
leaves that image alone, and a late lower preference cannot overwrite a better
success. If the query is unavailable or fails, successful current-document
images arrive in completion order. With a snapshot, unmatched native candidates
can supply an image until a matched candidate succeeds. These compatibility
paths preserve useful icons but do not promise DOM-order, media, type-hint or
size selection. The snapshot is one-shot; later DOM or theme changes do not
cause new discovery or selection.

A new document commit retires unfinished icon work, including a reload of the
same URL. Destroying the view ends its stream, while detaching its surface
keeps the native view and icon delegate alive. Already queued events stay in
order; receiving an image does not prove its document is still current.

SVG uses the registered public AppKit SVG reader when it can exclusively
identify that format. It rasterizes at the finite positive native size at 1x,
rounding fractional dimensions up, then normalizes to PNG for the existing
pixel decoder and history store. Native size can be inferred even without
authored dimensions. Other raster formats keep their existing decoder path.
Original encoded inputs and normalized PNGs are limited to 16 MiB, and output
to 4,194,304 pixels. AppKit parsing, drawing and encoding are synchronous;
these checks do not cap AppKit's internal allocations or execution time.

When the icon delegate is attached, each document commit queues
the `HeadParsed` load status, then a favicon event. Back and Forward restore
`Some(image)` from retained native history data. A missing, evicted or unobserved
value produces `None`, including a fresh document commit; your app should show
its fallback image. Native icon loading can subsequently supply a new `Some`.
Reloading an entry invalidates its previous document's retained image, including
shared same-document entries, before lookup. Decode failure supplies no replacement image. Servo's forwarded events retain
their existing engine behavior.

Each system view retains at most 8 MiB of unique encoded icon bytes and 128
image-history records, including the current entry. Known same-document
entries share retained bytes. Entries removed from native history are pruned
first, then least recently used records or data are evicted until both limits
hold. An image larger than the retention budget can be delivered initially but
cannot be restored from this store. SVG retention counts the normalized PNG,
which can exceed the budget even when its source is small. Unknown native
entries safely produce `None`; URLs are not used to guess document identity.
Detaching preserves this state, and destroying the view releases it. The limits cover retained history
image data; transient decoding allocations and queued events are separate.

Native URL, loading and back/forward availability notifications reconcile
history at the callback boundary, including before a navigation policy decision.
There is no history scan during Runtime event collection and no periodic SDK
update is needed to preserve silent same-document entries. Separately from the
image limits, each view keeps one retained native identity per item in the last
observed native history list. This O(n) membership metadata distinguishes new
aliases from old entries whose images were evicted; it has no additional entry
cap or image payload. A pointer slot is about eight bytes on 64-bit systems,
plus vector storage, and retaining an item can extend its native metadata
lifetime. This is not a total memory or callback-time bound. Removed items are
pruned at the next native boundary; normal commits preserve membership, detach
keeps it, and process invalidation or destruction releases it.

## Password autofill

When the user chooses **Fill Password**, request recognition on the active,
attached [system view](capabilities.md#password-autofill). Discovery runs only
on request. ExplorerKit installs no focus observer. Keep the AppKit event
loop running while you await each result.

In this example, your app supplies `choose_account`. Match accounts for the
active profile and full HTTPS origin, including the port. Return credentials
only after the user selects an account and you confirm the view is still
active. Return `None` on dismissal or a view switch.

```rust
let pending = runtime.request_password_autofill(view)?;
if let Some(request) = pending.await? {
    if let Some((username, password)) = choose_account(request.view(), request.origin()).await {
        request.fill(&username, &password).await?;
    }
}
```

A closed or foreign view fails immediately with `ExplorerKitError`.
The owned `PasswordAutofillFuture` resolves to `Ok(None)` if no form qualifies
or to `Err(PasswordAutofillError)` if recognition fails. On a match, you get
one `PasswordAutofillRequest`. Drop it to dismiss. Your app owns storage,
policy, presentation and authorization.

The main document must contain exactly one eligible login form. A separate
registration form can appear alongside it. ExplorerKit groups controls by
their [form owner](https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#association-of-controls-and-forms),
including controls outside the form. A second password input on the same
form disqualifies it, even if hidden.

Both login fields must be visible in the viewport and editable. ExplorerKit
uses WebKit's normalized [autocomplete tokens](https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#autofill-detail-tokens).
The text or email input must specify `username` or `username webauthn`.
The password input must specify `current-password`. Filling does not start
a passkey request.

The [form destination](https://html.spec.whatwg.org/multipage/form-control-infrastructure.html#attributes-for-form-submission)
must use HTTPS POST to the [same origin](https://html.spec.whatwg.org/multipage/browsers.html#same-origin)
in the current frame. Ambiguous forms, submitter overrides and registration
fields are ineligible.

WebKit runs a fixed function in a fresh application content world.
The reply returns to that invocation, which checks the original document,
form, fields and destination before each write. A new request replaces an
unfilled choice. Navigation and detach invalidate pending choices.
During a write, another request returns `PasswordAutofillError::Busy`.

Calling `fill` consumes the request and releases the values immediately if
the request is still valid. Dropping the future cannot cancel a write.
Never retry automatically. The result is `Result<(), PasswordAutofillWriteError>`.

| Write result | What the page may have received |
| --- | --- |
| `Ok(())` | Both writes and their notifications completed. The page can still change either value. |
| `Err(Stale)` | Neither field was written. |
| `Err(Partial)` | At least one field was written. This can include the password. |
| `Err(Unknown)` | WebKit could not confirm the result after release. Zero, one or both writes may have occurred. |

Page scripts can read values immediately and respond to untrusted
[`input` and `change` events](https://html.spec.whatwg.org/multipage/input.html#common-input-element-events).
Keep these views and values out of automation, logs and AI tools.
WebKit automation cannot enroll a view with a pending choice or a view
that has released credentials, even after a reload.
Filling never reads back the password, submits the form, confirms sign-in
or enables save offers.

## Password save offers

Use [password save offers](capabilities.md#password-save-offers) only for a
trusted native password manager. Once the user has enabled offers for the
active profile, register the manager on each eligible attached view. People
can then sign in on the website without another action before submission.

```rust
// manager is an Rc<dyn PasswordSaveDelegate>.
runtime.set_password_save_delegate(view, Some(manager))?;

// Before locking the vault, switching profiles or opting out:
runtime.set_password_save_delegate(view, None)?;
```

During `perform_all_updates`, the delegate's `request_password_save` method
receives one owned `PasswordSaveRequest`. This ExplorerKit API follows
[Servo's delegate request pattern](https://docs.rs/servo/0.6.0/servo/trait.WebViewDelegate.html#method.request_permission).
Queue the request for your UI and return without re-entering the Runtime.
Navigation does not wait for the account decision.

1. Check `view()` and `origin()` against the active view, profile and store.
   Treat `username()` as an unverified suggestion. Never infer the record to
   update from a prior Fill selection.
2. For an existing record, suppress an unchanged offer when
   `matches_password` returns `Ok(true)`. Dismiss on error. Resolve ambiguous
   accounts with the user or drop the request.
3. Show the site and account in trusted UI. Ask for **Save New** or **Update**
   of the exact chosen record. Recheck the profile and record before calling
   `request.confirm` with a storage callback. The callback receives a borrowed
   password once. The app is responsible for consent and secure storage.
   Never send credentials through events, logs, automation or AI tools.

Drop the request to decline. A delivered review stays answerable while the view
moves between pages of the same origin, because many sites load another page or
change the address straight after a login. These invalidate it:

- a load of another origin, even one that fails or becomes a download
- a main-frame form POST from a page with a password field, because the person
  may be correcting the password under review. A field that shows its password
  as text counts if its `autocomplete` names a password
- a delegate change, detach, process loss or view destruction

A sign-in sent any other way, such as by `fetch`, is not noticed. There is no
time limit, so the app decides how long to ask.
After invalidation, both comparison and confirmation fail with
`PasswordSaveError::Invalidated`. Re-enable after reattaching the view.
New views start with offers disabled. A missing attachment returns `NotReady`.
An existing native input delegate returns `Busy` and remains in place.

Only opted-in views run a main-document script in a separate WebKit content
world. It checks that submitting the [one eligible login form](#password-autofill)
triggered the [user-initiated navigation](https://html.spec.whatwg.org/multipage/nav-history-apis.html#dom-navigateevent-userinitiated).
It never reads field values. Both roles must have distinct, unambiguous names.
The native [submission notification](https://developer.apple.com/documentation/webkit/wkforminfo)
supplies a suggestion for the matching same-origin HTTPS POST. The SDK
waits for that navigation to finish at its destination with a 2xx response.
Another navigation before then drops the attempt.
Redirects, subframe submissions, registration, password changes and
JavaScript-only sign-ins are outside this scope.

A website can change a submission and can report a failed login with HTTP
200. A suggestion does not prove what the server received or whether the
sign-in worked. Do not update a record automatically.

## Evaluating JavaScript

`Runtime::evaluate_javascript(view, evaluation_id, script)` works for both
engines. Servo views use Servo's `WebView::evaluate_javascript`. System views
call WebKit's `evaluateJavaScript:completionHandler:` on the view's
`WKWebView`, on the AppKit thread. Either way, the result arrives later as a
`HostEvent::JavaScriptEvaluationResult` inside a `ExplorerKitEvent`.

### What the script sees

- The script runs synchronously in the main document's page world. Its result
  arrives asynchronously.
- It does not wait for Promises, a destination URL, the page to settle, or
  future DOM content.
- Evaluation itself does not focus, show, attach, navigate, or recreate the
  view. Your script can still have side effects in the page.
- Frames follow normal page rules: same-origin frames are reachable, and there
  is no way to pick a frame or world, or to reach cross-origin content.

### When a view is ready

A system view becomes ready at its first observed main-document commit
(WebKit's `didCommitNavigation`, reported as `HeadParsed`). The page does not
need to finish loading.

- Calling before that is accepted, and returns `WebViewNotReady`. The script
  is not saved for later.
- A hidden or detached view that stays alive stays ready.
- Your app must keep running the AppKit loop and calling ExplorerKit's update
  and drain functions. There is no background-activity or latency guarantee.

### Results

| Result | What you get |
| --- | --- |
| String, boolean, finite number, null, array, or object with string keys | `ok: true` and tagged JSON in `value_json`. A string becomes `{"type":"string","value":"text"}`. Array and object members are tagged too. |
| `nil` or `NSNull` from WebKit | `{"type":"null"}`. `undefined` is reported as null. |
| Empty content, such as `""` | A normal successful value, never an error. |
| JavaScript exception, including a syntax error | `EvaluationFailure`. WebKit does not separate compile errors from runtime errors the way Servo does. |
| Unsupported or cyclic value, non-string object key, non-finite number, nesting too deep, or encoding failure | `SerializationError` |
| A new page committed while the read was pending | `DocumentNotFound` |
| The web content process ended, or an unknown native failure | `InternalError` |
| The native view died while still logically alive | `InternalError` for pending reads; later calls return `WebViewNotReady` until a new commit |

A failure has `ok: false`, an `error_type`, and no `value_json`. Values are
whatever WebKit's bridge returns, so there is no exact support for
`undefined`, array holes, custom objects, or Servo DOM references. Return plain
JSON-compatible data when you need the same result on both engines.

If WebKit reports its "unsupported result" error (`WKErrorDomain` code 5)
because execution was interrupted, ExplorerKit reports `SerializationError`,
even though the script did not return a bad value. If the process then
terminates, only reads still pending get `InternalError`; results already
delivered are unchanged, and new calls return `WebViewNotReady` until the next
commit. The existing process-termination notification sends the single
`Crashed` event; evaluation errors never create another one. ExplorerKit never
reloads, recreates, or switches engines on its own.

### Evaluation IDs

- Match results by runtime, view handle, and your evaluation ID.
- IDs must not be blank, and must be unique among a view's outstanding
  requests. The same ID may be in use in different views at once.
- Unknown or destroyed handles, blank IDs, and duplicate pending IDs fail
  immediately, and produce no result event.
- A request stays outstanding until you receive or give up on its result.
  Use a fresh, increasing ID per view lifetime.
- Your own timeout does not stop the script. Stop waiting, ignore the late
  result, and don't reuse that ID while its result could still arrive.

### When the page changes

Every observed main-document commit (including a same-URL reload and a
committed history step) reports `HeadParsed`, then retires each still-pending
read with one `DocumentNotFound`. Starting a navigation (`Started`), or a
navigation that fails before committing, is not such a boundary.

A result finished before the commit stays a snapshot from the old page and is
ordered before the `HeadParsed` event, including after it moves into the
runtime's queue. Callbacks from retired requests are ignored. Single-page-app
changes without a commit keep snapshot-at-execution semantics. Two separate
evaluations are not atomic: if you need the URL, title, and content from the
same page, return them together from one script.

### Keeping results fresh in your app

ExplorerKit does not expose a document identity, so your app must guard against
stale results:

- Keep your own generation counter per view. Advance it when you process
  lifecycle events.
- Check the generation again when deferred work actually applies the result,
  not only when it arrives. Comparing URLs is not enough, because a same-URL
  reload is a new document.
- A result never proves its document is still current when you receive or
  apply it.

### Lifetime

While a view is alive, each accepted request gets at most one final result.
Results can arrive out of order. There is no hard deadline, and no final
result after the view is destroyed. Destroying a view ends its native lifetime
and discards both queues for the old handle. Cancel your own waiters; a new
view starts fresh with no carried-over requests. Results already delivered
cannot be taken back.

## Testing

See [Testing and validation](testing.md#system-web-view-on-macos).
