# Testing and validation

Use this page to pick the smallest check that proves your change works. Checks
are grouped by area. Each area lists fast automatic checks first, then manual
checks that need a device, simulator, or desktop session.

When you run a manual check, write down what you ran in the pull request: the
platform, the device or OS version, and the test page URL. A manual check that
was not run should be reported as "not run", not skipped silently.

## Desktop document events

After a change to native load callbacks, event queues or bridge filters,
check [finished documents](capabilities.md#finished-documents) through
`Runtime::drain_events`. Use an HTTP server on loopback. Record requests and
have the test page report when it loads. Run on WKWebView, WebKitGTK on X11
and native Wayland, and WebView2 with both presentation modes.

- Redirect two views to the same URL. Return 200 to one and 404 to the other.
  Check each original handle, final URL and supported status. Include a subframe.
- Hold the response before headers and then hold an image after commit in a
  separate load. Stop each load. Repeat the second case with `window.stop()`
  in the test page. In the control, call Forward with no forward history,
  release the image and check that the document still finishes.
- Replace a stalled page by command and by a link to the same URL. Check that
  only the winner produces a document event. Finish two loads before draining
  the queue and check both snapshots in order.
- Refuse a connection and truncate a response after commit. Check that neither
  the failure nor a generated error page produces a document event.
- Verify that Servo still reports load progress without a document event and
  that existing language bridges omit the new variant.

## Windows WebView2 page

On native Windows with WebView2 installed, run this test after changing the
Windows host, its dependencies, or Runtime attachment and destruction:

```sh
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit --features system-webview --test windows-webview2-page
```

The loopback page reports its dimensions, user agent, click and typed text
through its document title. The fixture checks the custom user agent against
the first HTTP request and JavaScript in both views. It checks Back and
Forward against native history flags, counts requests on the first Reload,
and stops a load while the server holds the response open. It destroys each view
while attached and reuses the app window for a fresh handle. The fixture also
exercises network document decisions, page dialogs, local document loading
and native close. It checks profile isolation and scoped clearing with
loopback HttpOnly cookies, localStorage and IndexedDB. It also checks
fresh and repeated clears, busy stores and inaccessible storage. When changing
store lifetime, also restart the browser with the same synthetic folder and origin.
Clear one named ID before opening any view, restart again and verify the
default and sibling still have their data while the cleared ID is empty.

The same test exercises composition with two pages on one parent.
It checks an occupied target, retry, page-local clicks before and after
moving and resizing, scrolling on both axes, navigation and target release.
After changing composition or input routing, also draw a rounded translucent
menu in a separate upper target. Change the page color and check the combined
window pixels at the center and corner. Verify the menu consumes its own
click and each uncovered page control receives exactly one click. Repeat
after moving and resizing the page.

Check the selected Windows dependency graph with
`cargo tree --manifest-path crates/Cargo.toml --locked -p explorerkit --features system-webview --target x86_64-pc-windows-msvc`.
For unattended use, build with `--no-run` and
launch the resulting test executable on a separate Win32 desktop. Check the
process exit code as well as the shutdown message.

## Windows password managers

On native Windows, rerun this check after changes to WebView2,
[password manager selection](../platforms/desktop.md#choose-a-windows-password-manager),
profiles, Fill, save offers or view lifetime. Leave `WEBVIEW2_USER_DATA_FOLDER`
unset so the fixture can use disposable profiles.

```sh
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit --no-default-features --features system-webview,password-autofill,password-autosave,find --lib webview::windows::password_tests::password_managers -- --ignored --exact --test-threads=1
```

The test maps local HTML to `https://fixture.test` in child window and
composition modes. It checks named and unnamed profiles, native autosave
settings, scoped clearing and rejection of legacy requests outside `Host` mode.
It does not exercise TLS, a live sign-in or WebView2's password prompts.

With synthetic accounts, the page checks the original fields and notifications
for a login next to registration, an external form control and `username webauthn`.
Cases include ambiguity, dismissal, replacement between writes, reload and
view destruction. When navigation is cancelled and the original document
remains active, the old choice must expire and a fresh request must work.
In `Host` mode, only a complete Fill with a registered delegate should
produce a review on a Runtime update. Check comparison, one-use confirmation
and revocation after navigation or a delegate change.

In both modes, the [password profile](../platforms/desktop.md#choose-password-storage-for-a-named-profile)
cases start with an empty built-in vault or custom provider. The built-in
case adds synthetic accounts through the public API, reopens the profile
and fills the selected account. It deletes that account, rejects a stale
picker, renames the other account, changes its password and fills again.
After the last deletion, reopening must show an empty list. The test uses
real DPAPI and simulates responses to Windows Hello and Windows sign-in.
Check that unavailable Hello triggers one fallback and cancellation at
either prompt stops the operation. Disabling Fill verification must leave
account management protected. Changing the setting must invalidate an
open picker and a Fill awaiting its final target check. Simulate a loss
of foreground at both points and check that no labels or values reach
the caller or page. The fixture does not validate an interactive Windows
sign-in.
The custom case supplies synthetic accounts through the provider.
Both cases check the verification window, dismissal, cross-request
choices, changed revisions, reload and closure.

After changing provider selection, authorization or storage, also run
the Windows tests for conflicting edits, denied access, cancellation,
failed file replacement, invalid records and encrypted data copied
between profiles or origins.

```sh
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit --no-default-features --features system-webview,password-autofill --lib password_manager
```

## Quick checks

These run in a few minutes on any OS and do not compile Servo.

| Area | Command |
| --- | --- |
| Servo-free Rust crates | `cargo test --manifest-path crates/Cargo.toml -p explorerkit-embedder -p explorerkit-host -p explorerkit --locked` |
| React Native types | `bun run --cwd packages/react-native-explorerkit typecheck` |
| React Native package build | `bun run --cwd packages/react-native-explorerkit prepare` |
| React Native unit tests | `bun test packages/react-native-explorerkit/src/__tests__` |
| Commit messages | `bun run commitlint --from <base> --to HEAD` |
| Docs | Check changed links, then `git diff --check` |

> [!NOTE]
> Two of the React Native unit tests exercise macOS build scripts. They fail
> on Linux and Windows.

## System view script opt-ins

When a capability adds or changes automatic scripts, build `system-webview`
with and without defaults. Repeat with `find`, `favicon` and both together.
Inspect the library Cargo reports for each build. Check for the Find matcher,
the WebKitGTK document identity script and the macOS icon snapshot. Only
the requested scripts should be present. Check the combined features when
two dependencies select different options.

Load a page with text and a declared icon. Without `find`, verify that a live
view returns `FindError::Unsupported` and a closed handle still fails immediately.
On Linux, check the document identity in the private world before searching.
On macOS, check that only `favicon` with `private-api` produces an icon event.
Exercise explicit host evaluation where supported in both builds.

## macOS password autofill

Rerun the focused Runtime test when password autofill, view lifetime or WebKit
changes. Use macOS 27 or later to exercise writes. The same fixture checks
the unsupported result on macOS 14 through 26.

```sh
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit --no-default-features --features system-webview,password-autofill --test macos-system-configuration -- --password-autofill
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit --no-default-features --features system-webview --test macos-system-configuration -- --password-autofill
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit --features servo,system-webview,password-autofill,find,favicon,webkit-automation --test macos-system-configuration -- --password-autofill
```

The test uses a hidden window, a disposable named store and local HTML
with a synthetic base URL. It does not test TLS. The page independently
checks the original, live and replacement fields, notifications and
submission. Check that only the login changes when registration appears
first, including when a login field uses an explicit form owner. Cases
also cover `username webauthn`, a second login appearing between writes,
same-URL views and reloads, dismissal, unsafe destinations, synchronous
replacement and view retirement.
The mixed build checks Servo rejection and WebKit automation eligibility
without opening an automation connection.

## macOS password save offers

Rerun these checks after changes to submission handling, lifetime, automation
eligibility or WebKit. The hidden native fixture checks per-view registration,
a competing native client, opt-out, detach and unsupported hosts.

```sh
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit --features system-webview,password-autosave --test macos-system-configuration -- --password-save
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit --no-default-features --features system-webview,password-autosave --test macos-system-configuration -- --password-save
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit --features servo,system-webview,password-autosave,password-autofill,find,favicon,webkit-automation --test macos-system-configuration -- --password-save
```

For submission changes also exercise a disposable loopback HTTPS login in
an isolated view with synthetic data and a test-only trust pin. Check one
normal POST for each allowed navigation, none for denial and no credential
contents in events or output. Check the exact origin and view, confirmation,
dismissal and unchanged comparison after navigation. Include a result page
with an iframe, a duplicate field removed during submit, a scripted submission
and an HTTP error. Give login and registration the same names and destination.
Only the login POST should trigger a review. Repeat with `username webauthn`,
external controls and two eligible logins. Neither login should trigger
a review in the last case. Hold a review across navigation,
opt-out, detach and destruction. Verify that neither comparison nor
confirmation can succeed afterward.

## Desktop Find

Run the request and session tests when changing Find ordering or view lifetime.

```sh
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit-embedder -p explorerkit --features explorerkit/find --lib find
```

For changes to the matcher, native execution, or cleanup, also test
[`Runtime::find`](../concepts/runtime.md#find-text-in-the-current-document)
on each affected system view with `system-webview,find`. Load the same URL
in two views. Start with a selection and three visible matches, including
a word split by inline markup.
Check the active and inactive pixels against the reported positions, wrap in
both directions, replace the query, and repeat with an absent term. Drop
intermediate requests and a Clear request.

Extend and shorten a query that still matches all three words. Pause the
preparation reply while the view keeps drawing. Check the active and inactive
pixels before, during and after the pause. The old marks should remain
visible until the replacement is ready. Check that the new marks fit the
new query and the first match becomes active. Repeat with a superseded
zero-match query, a failed replacement and a dropped Clear followed by
an immediate restart.

Block the renderer briefly with an offscreen match. Dismiss once during
preparation and once after dispatching the reveal. Check scroll position,
selection events, page-visible ranges, and highlight pixels at cleanup and
again on later frames. Only the dispatched reveal may move the original
document before cleanup. Repeat with replacement, a view switch, navigation,
same-URL reload, and close.

## Linux X11 WebKitGTK

Install the [Linux desktop dependencies](../platforms/desktop.md#embed-a-webkitgtk-page-on-linux-x11).
Check the compatibility host with its feature enabled:

```sh
cargo clippy --manifest-path crates/Cargo.toml -p explorerkit --all-targets \
  --no-default-features --features system-webview --locked -- -D warnings
```

After changing a Servo surface file or the mixed host, also check the build
that links both engines. It compiles Servo. On Ubuntu 24.04 the WebKitGTK
packages plus `build-essential`, `clang`, `cmake`, `llvm`, `m4`, `nasm`, and
`python3` are enough for this check:

```sh
cargo clippy --manifest-path crates/Cargo.toml -p explorerkit --all-targets \
  --features servo,system-webview --locked -- -D warnings
```

For native validation, run on X11 or Xvfb with `G_DEBUG=fatal-criticals`.
Attach a local HTML page to an app-owned XCB window at a nonzero viewport
origin. Confirm the page paints.
Enlarge the viewport and click a DOM element in the newly exposed area.
Confirm that the click is trusted and repaints the page. Detach the view,
close its first parent, and reattach to a second parent. Verify the page
retains its state and that destroying the view removes its X11 child.

Keep the X11 window and the GTK loop running during the check. The standalone
SDK proof covers ExplorerKit's host. To verify a GPUI integration, repeat the
paint, resize, and click checks in the app's own canvas.

For mixed routing, run a Linux consumer with `servo` and `system-webview`.
Create both engines in one Runtime session. Navigate each handle to a
different page and verify title events carry the matching handle. Exercise
Servo commands and attach, resize, and destroy the WebKitGTK view while
Servo remains live. Repeat with GTK unable to initialize while X11 remains
available to Servo. The explicit WebKitGTK request should return an error
and a subsequent Servo navigation should complete.

For Linux WebKitGTK navigation changes, run both host configurations. Navigate
one view from A to B, then use Back, Forward, and Reload. Verify the current
URL, ordered history, navigation flags, and matching view handle. Press the
mouse's back and forward buttons over the page (X11 buttons 8 and 9) and
verify the same history moves and the page receives no click. Hold two
loopback responses open, stop one view, and verify its loading flag clears and
the other view keeps loading.

For Linux WebKitGTK JavaScript changes, load the same local URL in two views
and edit each document differently. Request both values through Runtime,
overlap requests, and check result IDs, view handles, and tagged values.
Exercise a pending request as its document or view goes away, then verify
that later evaluations reach the new document.

For WebKitGTK user-agent changes, compare the first loopback request with
`navigator.userAgent` for a root and its related child. Check omission, two
appended products and a custom base with a suffix. Verify rejected products
fail root creation. Check that a Servo page in the mixed host keeps its default.

For Linux WebKitGTK child creation, use trusted X11 clicks on a loopback page
with a `target="_blank"` link and a button that calls `window.open`. Verify
default denial requests no destination. Then accept the requests and check
that the link opens in its own slot with a null opener. Have the second child
send one same-origin message to its opener and close. Check the opener and
sibling handles, the child's single `Closed` event, and removal of its X11 slot.
Run this through both the standalone and mixed Runtime hosts.

For Linux WebKitGTK input method changes, run fcitx5 or IBus with
`GTK_IM_MODULE` set. Compose text in a page field. Verify the composition
text shows in the field, the candidate list sits at the caret, the page gets
`compositionstart`, `compositionupdate`, and `compositionend`, and the
committed text matches.

For Linux WebKitGTK close handling, call `window.close()` in an app-created
view whose history has one entry. Verify one `Closed` event, removal of its
X11 slot, and `UnknownWebView` from a later `load_url`. Repeat after a second
navigation and verify the view stays live. Run this through both hosts.

For Linux WebKitGTK storage changes, verify the standalone and mixed hosts
against a local HTTP origin. Set one persistent and one session cookie with
`HttpOnly` in the first view. Check the second live view's request for both
cookies. After clean shutdown and restart with the same data directory and
program name, check for the persistent cookie and a local storage marker.
When a change affects storage locations, first write the marker on the base
revision and verify it remains readable after updating.

## Linux Wayland WebKitGTK

Run the [Wayland mixed host](../platforms/desktop.md#composite-webkitgtk-on-native-wayland)
under a native compositor with XWayland disabled and `DISPLAY` unset. Render
a Servo page through a dedicated Wayland EGL backing surface while a WebKitGTK
page presents frames to the same host. Check viewport dimensions and target
the newly exposed part of a resized WebKitGTK text field. Submit the focus,
pointer press and release, and all key transitions through Runtime. Repeat
with fresh fields during ordinary CPU load. Assert that focus precedes the
first key, the field receives the exact text, and the trusted click and each
key pair are delivered once. WebKit may emit DOM `click` after the first key.
After the resized frame arrives, send line and pixel wheel deltas through
Runtime over a nested scroll area in the newly exposed region. Verify that
the intended area scrolls in each direction and an adjacent area stays put.
Wait for WebKitGTK to focus an editable field. Send a preedit and commit
`你好`. Verify that the page receives composition events and the field
contains exactly one `你好`. In a fresh field, send a preedit and cancel.
Verify that the field is empty after the composition ends. Record whether
each input came from Runtime simulation or a physical device with a host
input adapter.

Accept a child opened by a page action with `window.open`. Verify that its
original related page renders in the supplied slot, that the opener
receives the child's `postMessage`, and that `window.close()` emits one
`Closed` event. Check that the child handle is retired and the opener
remains live. Include a denied request and an implicit `noopener` link.
See [opening and closing windows](https://html.spec.whatwg.org/multipage/nav-history-apis.html#opening-and-closing-windows)
and [composition events](https://www.w3.org/TR/uievents/#events-compositionevents).

Detach or destroy the WebKitGTK view, verify frame delivery stops and Servo
stays live, and repeat the X11 native control.

## macOS WebKit automation

The durable native test exercises the public Rust API and standard driver
commands together. It owns the adapter's existing-view lifetime, session-local
mapping, native creation/error retirement, shared dialog and teardown guarantees.
Rerun it when the macOS adapter, installed WebKit, minidriver pin/patches, or
view/prompt ownership changes. It needs an interactive macOS desktop, Bun and a
compatible local helper; it never downloads or builds that helper.

Reuse the app's existing Cargo target across worktrees. For the desktop example:

```sh
export CARGO_TARGET_DIR="$PWD/examples/desktop-winit/target"
cargo test --manifest-path crates/Cargo.toml -p explorerkit-embedder --locked
cargo test --manifest-path crates/Cargo.toml -p explorerkit \
  --no-default-features --features webkit-automation --lib --locked -- --test-threads=1
EXPLORERKIT_MINIDRIVER=/absolute/path/to/minidriver \
  cargo test --manifest-path crates/Cargo.toml -p explorerkit \
  --no-default-features --features webkit-automation \
  --test macos-webkit-automation --locked
```

Without `EXPLORERKIT_MINIDRIVER`, the native test reports a skip; a successful
Cargo exit alone is not native acceptance evidence. Set
`EXPLORERKIT_AUTOMATION_EVIDENCE` to a fresh output directory to retain the client
result and protocol transcript. The harness runs both Runtime drop and explicit
shutdown, retaining their evidence in separate subdirectories. Repeat with `EXPLORERKIT_SELECTION_HOOK=1` when
changing the optional presentation callback.

`EXPLORERKIT_RETIREMENT_PROOF=1` selects the focused back-to-back creation
retirement proof plus pending-work teardown. It uses the same batch assertions
as the full client and records its mode in the result. It does not replace full
native acceptance; keep unrelated full-suite failures visible when using it.

The client compares standard window handles and BiDi trees with live SDK views,
checks document state through standard script execution, and verifies helper
reaping. Terminal process-loss callback tests exercise captured native blocks;
they do not kill a real WebContent process. Known native protocol defects remain
listed in [capabilities](capabilities.md#native-automation).

Set `EXPLORERKIT_SCRIPT_MESSAGES_PROOF=1` on the integration command above to run
the offscreen script-message regression. This mode prohibits AppKit activation
and keeps both views offscreen. It checks ordered duplicates from the selected
view while the sibling has a standard driver command pending. It also checks
consumer wakeups, queue limits, and subscription retirement. The fixture uses
explicit custom events for cue delivery and checks that a synthetic
`pointerdown` is ignored. Testing genuine user input requires a separate
consumer run. Rerun this mode when script messages or document, attachment,
or session lifetime changes.

Changes to helper packaging also need a signed-copy launch, inherited-FD
handshake and teardown check against system frameworks. Ad-hoc signing proves
local launch only; it does not prove notarization or release distribution.

## Rust with Servo

These compile Servo, so run them on a prepared machine with Servo's build
dependencies installed.

```sh
# Facade behavior with the Servo backend
cargo test --manifest-path crates/Cargo.toml -p explorerkit --features servo --locked

# The full workspace, when you have the time and disk space. explorerkit-ffi
# builds here with no engine: its unit tests run against the fake host, and the
# Servo C boundary test is skipped (see ExplorerKitFFI (macOS) below).
cargo test --manifest-path crates/Cargo.toml --workspace --locked

# One real-Servo test that covers shared engine ownership, reuse with zero
# views, popups, and final shutdown in one process
cargo test --locked --manifest-path crates/Cargo.toml -p explorerkit-embedder \
  --features servo popup_and_process_runtime_lifetimes_share_one_real_servo_proof \
  -- --test-threads=1
```

Servo can only start once per process, so real-Servo tests cannot use a fresh
engine per test. That is why the last test runs on one thread and checks
several lifetimes in sequence.

When Servo crash callbacks, evaluation correlation or event routing change, run
the conditional crash-settlement regression in `explorerkit-embedder`:

```sh
cargo test --manifest-path crates/Cargo.toml -p explorerkit-embedder \
  --features servo observed_crash_settles_only_pending_reads_on_its_registered_view --locked
```

This checks existing crash/result ordering, finalized outcomes, late callbacks,
reused IDs, sibling and registered-child isolation, destruction and native close
through Runtime's event queue. It invokes the callback translation directly;
it does not induce a native crash or prove renderer survival or recovery.

### Native Stop and current loading

When command routing, native readiness/lifetime or the relevant dependencies
change, rerun the Stop/query regressions in the embedder, macOS facade, Android host
and ExplorerKitFFI. They cover explicit unsupported errors before deferred
queues, preserved pending loads and lifetimes, and current state independent
of queued completion events.

```sh
cargo test --manifest-path crates/Cargo.toml -p explorerkit-embedder --locked
cargo test --manifest-path crates/Cargo.toml -p explorerkit --features servo,system-webview --lib --locked -- --test-threads=1
cargo test --manifest-path crates/Cargo.toml -p explorerkit-host-android -p explorerkit-ffi --features explorerkit-ffi/servo --lib --locked
```

Native acceptance also uses a temporary local HTTP fixture with held headers,
a redirect destination and a streamed committed page. Through public Runtime,
observe loading before Stop and false while the response remains held, retained
partial content/rendered pixels, native identity/history, subsequent navigation,
Stop followed by a new load or same-URL reload, detached views, original
children and sibling isolation. Do not infer cancellation completion from the
method return or synthesize a load-complete event. Record the fixture revision,
commands, timings, results and limits in the PR; remove the one-time machinery.
This does not prove per-navigation outcome attribution or all-network quiescence.

### ExplorerKitFFI (macOS)

```sh
for features in servo system-webview system-webview,private-api servo,system-webview ""; do
  cargo test --manifest-path crates/Cargo.toml -p explorerkit-ffi --features "$features" --locked
done
```

The crate's Cargo features name its engines, with none by default, and the
boundary drives `MacOsViewHost` for either. A build with no engine still
creates runtimes and refuses every view as UNSUPPORTED, which one test checks
through the exports. Another checks that each build hosts exactly the engines
it compiles in.

The unit tests drive the boundary through a fake host: handles that are never
reused, wrong-thread and nested calls, panics that retire the runtime, every
command, per-view failure, closed views beside working siblings, recovery
from a RUNTIME_ERROR by destroying and recreating the runtime, engine errors
that still deliver every view's events, system views that refuse forwarded
input and leave Servo unclaimed, reserved store ids that refuse system views
but not Servo views, a NULL store id that selects the default store, and the
parent `NSView` retain and release
through libobjc.

The `c_boundary` test builds the static library, compiles `ExplorerKitFFI.h`
as C++17 with static layout and contract-number checks, links it, and runs a
C++ program in normal and `-DNDEBUG -O2` builds. It needs the `servo` feature,
and builds the library with `system-webview` too when the test has it. It calls
the twelve exports without a window: runtime and view handles, the system web
view engine (INVALID_ARGUMENT for the runtime's reserved all-zero store_id, OK
for a NULL store_id, or UNSUPPORTED without `system-webview`), stale and
cross-kind handles, wrong-thread calls, exact command byte handling (bad
UTF-8, bad JSON, oversized input), detached commands and input, view destroy
beside a sibling, runtime destroy, and last-error truncation.

It also compiles and links `macos_native_lifecycle.mm`, which attaches a
real AppKit view, loads a page, resizes, sends input, detaches, reattaches,
and replaces the runtime, checking the view's retain count after each attach,
detach and runtime destroy. Then it attaches two views to one runtime, checks
that each reports only its own events, and destroys one while the other keeps
working. With `system-webview` it then runs a system view alone (page events,
a navigation request and an alert answered by command, input refused as
UNSUPPORTED, detach and reattach), a system view on WebKit's default store
from a NULL store_id, a Servo view and a system view in one runtime, and a second runtime whose system view works beside the runtime that
owns Servo. It opens a window, so it runs only with
`EXPLORERKIT_RUN_APPKIT_LIFECYCLE=1` in an interactive macOS session. With
`EXPLORERKIT_FFI_EVENT_TRANSCRIPT=<file>` it appends every update's events to
that file.

### ExplorerKitFFI (iOS)

```sh
cargo clippy --manifest-path crates/Cargo.toml -p explorerkit-ffi --features system-webview --target aarch64-apple-ios --all-targets --locked -- -D warnings
cargo clippy --manifest-path crates/Cargo.toml -p explorerkit-ffi --features system-webview --target aarch64-apple-ios-sim --all-targets --locked -- -D warnings
```

With `system-webview` on iOS the boundary drives `IosViewHost`, so every view
is a system WebKit view. Servo does not build for iOS, so `servo` there adds no
engine. The unit tests run on macOS only. The simulator check below runs the iOS
static library through the C header alone:

```sh
xcrun simctl boot <simulator UDID>
crates/explorerkit-ffi/tests/run_ios_simulator_lifecycle.sh <simulator UDID>
```

The script takes a booted simulator's name or UDID, builds the library for
`aarch64-apple-ios-sim`, compiles `ios_simulator_lifecycle.mm` into a UIKit
app, installs and runs it, and passes only when the app prints
`EXPLORERKIT_IOS_FFI_PROOF PASS`. The app serves its own fixtures from a local
HTTP server. It checks wrong-thread calls, a view on WebKit's default store
(a NULL store_id) that attaches and loads a page, Servo refused as
unsupported, an unknown engine, attach to a `UIView` and a second attach, a load, input
refused as unsupported, a denied and an allowed navigation request, the
viewport width, real `alert`, `confirm` and `prompt` dialogs answered by
command, events tagged per view on two views, a view destroyed with a prompt
open (the page gets null), detach and reattach, and runtime destroy leaving
stale handles. It does not check the parent's retain count, a page closing
itself, a failed view, or recovery after a panic.

It protects the guarantee that ExplorerKitFFI on iOS keeps the same handles,
statuses, threading and event JSON as on macOS while driving system WebKit
views. The FFI boundary owns it. Rerun it on the oldest and newest supported
iOS simulators after changing the FFI crate, the iOS host, or the shared
Apple WebKit core. It needs a booted simulator, so plain `cargo test` does not
run it. The hand-started Apple XCFramework workflow does, against the packaged
simulator slice ([iOS](#explorerkitffixcframework-system-webview-set)).

## Test pages

Most manual checks use the shared pages in
[`examples/fixtures`](../../examples/fixtures/README.md). Serve them from the
repository root:

```sh
python3 -m http.server 8481 --directory examples/fixtures
```

Then load `http://127.0.0.1:8481/smoke/index.html`. The page shows **Smoke
fixtures ready** when it loads. The Kotlin examples and the package test app's
Android build bundle the pages and serve them on the same port inside the app;
`examples/react-native-app` doesn't.

A page that loads only proves that page loads. It does not prove that
ExplorerKit fully supports the feature the page tests. Support claims live in
[What works where](capabilities.md).

Every example should be able to show the same basic behavior: render a page,
load an initial URL, load a new URL, reload, go back and forward, focus and
blur, survive surface attach, resize, and detach, keep rendering from the
app's own event loop, and report URL, title, load, history, focus, and error
events.

## Desktop

### macOS

#### Explicit site-data transfer

Rerun these checks when the portable operation lifecycle, WebKit store
selection or committed database reader, Servo cookie or storage API, or
destination navigation gate changes.
The native tests use an interactive AppKit session, loopback servers, and
fresh synthetic stores.

```sh
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit-embedder
cargo check --manifest-path crates/Cargo.toml --locked -p explorerkit --features servo
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit \
  --features system-webview --lib committed_storage
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit \
  --features system-webview --test macos-site-data
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit \
  --features servo,system-webview --test macos-site-data
cargo test --manifest-path crates/Cargo.toml --locked -p explorerkit \
  --features webkit-automation --test macos-site-data
```

The reader unit tests check exact origin markers, committed WAL snapshots,
decoding, and rejection of an unrecognized database. The WebKit-only
fixture checks store and origin isolation, Unavailable on WebKit's default
store, cookie opt-in, live updates across a commit, cold saved data,
cancellation, and teardown. The mixed
fixture exercises the first Servo request and script, shared-store merge, HTTP cookie scope,
preflight, and the terminal destination gate. The network fixture uses HTTP.
Servo's native HTTPS cookie getter verifies the transferred Secure metadata.
The automation-enabled run checks the selected store for the first
automation-enabled view using the same fixture. It requires no WebDriver
helper.

#### Engine configurations

For changes to macOS engine feature flags, host ownership or shared frame
types, check each [build configuration](macos-system-webview.md#set-up)
separately. An all-features run cannot prove either single-engine build:

```sh
for features in servo system-webview system-webview,private-api servo,system-webview,private-api; do
  cargo test --manifest-path crates/Cargo.toml -p explorerkit --locked \
    --no-default-features --features "$features" --lib -- --test-threads=1
done
```

The facade's build-selection tests check the exact `compiled_engines()` list,
the unchanged Servo default, unavailable-engine errors, and sibling/registry
cleanup after failed creation. The WebKit-only run also retains the system
callback, evaluation and lifecycle regressions. Run the portable quick checks
above to preserve the no-engine configuration.

The shared Apple WebKit core also compiles for iOS, where `IosViewHost` uses
it. After changes under `crates/explorerkit/src/webview/apple` or
`crates/explorerkit/src/webview/ios`, check both iOS targets:

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim  # once
for target in aarch64-apple-ios aarch64-apple-ios-sim; do
  cargo clippy --manifest-path crates/Cargo.toml -p explorerkit --locked \
    --no-default-features --features system-webview --target "$target" \
    --all-targets -- -D warnings
done
```

The iOS host's behaviour in [capabilities](capabilities.md#ios-system-webkit-rust)
rests on a one-time simulator run, recorded in the pull request that added
`IosViewHost` with its revision, runtimes and results. Before claiming more
for the iOS host, or after changing its attach, prompt or teardown paths, run
a simulator check again and record it the same way.

For iOS user-agent changes, queue a loopback URL before attachment. Compare
the first request with `navigator.userAgent` for omission, an appended product
and a custom value. Check the application name in both iPhone and iPad desktop
content modes, where the native defaults can differ.

For native acceptance, compile the same app-owned `MacOsViewHost` consumer
source in the three engine configurations. Keep its constructor, delegate,
`SurfaceFrame` and GPU resource signatures unchanged. Inspect each actual
consumer's normal/build dependency graph: WebKit-only must exclude the Servo
engine/rendering dependency chain, and Servo-only must exclude the WebKit
integration chain. Verify the legacy flag enables both without explicitly
enabling the two individual flags alongside it.

Exercise real native placement, loading, evaluation, input, resize,
detach/reattach, original popup children, sibling isolation and cleanup in
each applicable configuration. Include WebKit store reopen and Servo GPU
frame/completion evidence. Check staged and closed WebKit children are released
on updates even when no live views remain, before the app's parent-view
delegate drops. Record the native evidence and limitations with the change;
placeholder-host tests do not establish browser behavior. Use the existing
application Cargo target and one native build stream.

Automatic checks:

```sh
cargo check --manifest-path examples/desktop-winit/Cargo.toml --locked

RUSTC_WRAPPER=sccache CARGO_TARGET_DIR=/tmp/explorerkit-gpui-target CARGO_PROFILE_DEV_DEBUG=0 \
  cargo check --manifest-path examples/desktop-gpui/Cargo.toml --locked
```

Manual check, whole window (`winit`):

```sh
cargo run --locked --manifest-path examples/desktop-winit/Cargo.toml -- \
  --smoke http://127.0.0.1:8481/smoke/index.html
```

A window shows **Smoke fixtures ready**, the page stays aligned when you
resize the window, and the terminal prints surface attach, resize, and detach
events, URL, load, and focus events, and `smoke result=pass`. Smoke mode exits
with code 0 after the page finishes loading, or 1 on timeout, error, crash, or
early window close. The default timeout is 30 seconds; change it with
`--smoke-timeout-ms <ms>`.

Manual check, part of a layout (GPUI):

```sh
RUSTC_WRAPPER=sccache CARGO_TARGET_DIR=/tmp/explorerkit-gpui-target CARGO_PROFILE_DEV_DEBUG=0 \
  cargo run --locked --manifest-path examples/desktop-gpui/Cargo.toml -- \
  http://127.0.0.1:8481/smoke/index.html
```

GPUI's own UI surrounds the Servo area, the page shows **Smoke fixtures
ready**, the Servo view stays aligned with its slot when you resize, and the
footer shows URL, load, title, and the latest event.

### Multiple views on macOS

```sh
RUSTC_WRAPPER=sccache CARGO_PROFILE_DEV_DEBUG=0 FREETYPE2_NO_PKG_CONFIG=1 \
cargo run --locked --manifest-path crates/Cargo.toml -p explorerkit \
  --features servo --example multiple-native-views -- --smoke
```

This creates two independent pages in separate native views. It checks
JavaScript, input, navigation, history, and resizing in each one, closes
either view, creates replacements, and creates a page after a period with no
views. It prints `multiple-native-views result=pass` after final engine
shutdown. It uses data URLs, so it needs no test page server. Leave out
`--smoke` to keep both pages open. It does not cover clipping, overlap, hiding
and showing views, or GPU frame export.

### Final shutdown on macOS

The [GPUI shutdown check](../../examples/desktop-gpui/README.md#shutdown-check)
covers cleanup when a window closes or the app quits, with both orders of
logger setup, and with shutdown through the original host or a fresh
replacement host. Every combination must exit successfully.

That check does not cover SharedWorker shutdown stalls. When a host changes
its [final process-exit policy](../concepts/surfaces.md#final-process-exit-when-servo-shutdown-stalls),
check a no-worker normal exit and a SharedWorker deadline exit with the actual
terminal primitive. Reopen each disposable profile in a new process and check
one persistent cookie and one app-owned saved marker. Record the revision,
commands, deadline observations and limits in the PR; keep one-time proof tools
out of production source. A consumer app must also check its own update and
relaunch ordering.

### GPU frame export on macOS

For `OffscreenSurface::exportable()`, check by hand that you can: consume
frames from two live pages, confirm 32BGRA orientation and exact pixel size,
use up all three pool slots and release them, resize across scale changes, and
close either view while the other keeps responding. This needs an interactive
macOS session.

### System web view on macOS

After changing user-agent composition, system view creation or popup handling,
run the focused WebKit regression with a hidden window.

```sh
cargo test --manifest-path crates/Cargo.toml -p explorerkit --locked --features system-webview --test macos-system-configuration -- --user-agent
```

It compares the first loopback request, redirect and child request with
`navigator.userAgent` for the default, appended and custom cases. It also
checks the opener, store, reattachment and a new root on the same host.
Run the same command with `--features servo,system-webview` to check that
Servo keeps its own user agent alongside the WebKit override.

Rerun these when you change `MacOsViewHost`, system JavaScript evaluation,
or system favicon decoding, history retention, callback scheduling, child callbacks
and native lifetimes.

Automatic regressions (macOS):

```sh
cargo test --manifest-path crates/Cargo.toml -p explorerkit --features servo,system-webview,find,favicon --lib --locked
cargo test --manifest-path crates/Cargo.toml -p explorerkit --features servo,system-webview --test macos-system-configuration --locked
```

The configuration regression runs on the process main thread. It checks that
configurations share the native pool and store while preferences and content
controllers stay independent. On macOS 14 and later, its AppKit fixture also
checks the [inactive scheduling policy](macos-system-webview.md#control-inactive-scheduling)
through the Rust runtime. It uses a temporary named store and verifies native
policy readback, popup inheritance, retry, and same-document reattachment.
The same fixture exercises [page snapshots](macos-system-webview.md#page-snapshots)
through the public runtime, including physical dimensions, pixel orientation,
and a stalled page. It also checks [navigation policy](macos-system-webview.md#navigation-policy):
an allowed and a denied link click, independent ids on two views, a stale
answer, and a view destroyed with an unanswered request (cancelled). Against
a local HTTP server it checks that the app's own load, reload, back, forward
and reload of a POST result are not asked, including a reload and loads issued
right after a first attach. It checks that a script `location` change, a form
submission, a fragment click, a server redirect's target and a popup's first
load are asked, as is the page repeating a load or reload the app stopped or
left with back at once. It answers a real `alert`, both `confirm` answers and
three `prompt` answers (typed, default, cancelled) through the Runtime, and
destroys a view with a dialog still pending. Rerun it after changing snapshot admission, navigation policy, WebKit
configuration, pixel conversion, native view ownership, or the WebKit
runtime. The fixture needs an interactive macOS desktop.

These cover callback and runtime queue ordering, retiring pending requests on a
same-URL commit, evaluation ID reuse, closing and replacing sibling views, and
both orderings of process-termination and evaluation errors. Native-result wake
regressions check publication before notification, released callback borrows,
coalesced deferred drains, independent host wakers and stale-result suppression.
Favicon regressions
also check decoded first-frame pixels, malformed and oversized data, missing
private-selector handling, per-view retirement at commit, process termination
and destruction, retained history identity and reload invalidation, shared
same-document data, byte and entry limits, eviction and orphan cleanup. Native
membership regressions distinguish new silent aliases from preexisting evicted
entries, prune during guarded navigation before retention, and keep native
membership independent of the image-record budget. Cached-state regressions
cover initial values, burst coalescing, result-before-state ordering and stale
generations without a native view.

Manual check in an interactive AppKit app:

For callback scheduling changes, also use an otherwise idle native host whose
waker schedules owning-thread updates and event drains. Check delayed title,
load, evaluation and favicon results, original child creation and native close,
source/child independence, and a separate native runtime's waker. Do not supply
periodic SDK updates to rescue a missing notification. Also cover delayed URL
changes, silent same-URL aliases followed by Back to current and older aliases,
reload, image eviction and foreign JavaScript traversal without refetch rescue,
Stop/failure/replacement/redirect, detach/reattach, construction failure and
same-handle native replacement. Verify initial observations before SDK root
navigation and before returning original children, one registration per native
lifetime, removal before native release, stale-generation suppression and child
survival after source destruction. Explicit idle collections must perform no
native state/history reads. Audit new native symbols and build/link against the
packaged macOS 14.0 deployment target. Record the actual runtime OS; a minimum
deployment-target build is not an older-OS runtime test. This check preserves
Servo animation pacing and does not remove the host's own AppKit/input work.

1. In one app-owned slot, create and destroy both `Servo` and `SystemWebView`
   views while a sibling Servo view keeps responding.
2. The system view must resize with its slot; accept native pointer, scroll,
   focus, text, and IME composition input; load, reload, go back and forward;
   report URL, load (`Started`, `HeadParsed`, `Complete`), provisional-failure
   `Error`, title, history, crash, and navigation-state events; reject forwarded
   `HostInputEvent`s; and deny new windows by default and downloads.
3. Recreate the view and restart the app with the same
   `WebKitDataStoreIdentifier`. Cookies, local storage, and IndexedDB must
   persist. A different identifier must give isolated storage.
4. Load `https://www.youtube.com/watch?v=aqz-KE-bpKQ`. On macOS 26.5.1, Servo
   shows YouTube's "Your browser can't play this video" message at `0:00`,
   while the system view plays the video.
5. For JavaScript evaluation, use a real app with runtime system views. Cover
   calls before the first commit, during loading, on cookie-gated and changing
   pages, with two views at once, on hidden views, and across navigation,
   reload, history traversal, failed navigation, and single-page-app changes.
   A standalone `WKWebView` demo or a successful compile is not enough.
6. With `favicon` and `private-api` enabled, use two runtime system views with distinct declared
   PNG/ICO icons, including relative and cross-origin URLs. Inspect the owning
   view handle, pixel channels, row order and semitransparent pixels. Exercise
   reload, failed navigation, icon-free destinations, delayed loads,
   detach/reattach and destruction while a load is pending. For Back/Forward,
   verify exact retained pixels with no new icon requests, both retention limits,
   eviction fallback, oversized initial-only images, duplicate URLs, same-document
   history, stale completions and pruning. Confirm `HeadParsed` precedes the commit
   favicon event and missing data reports `None`. Confirm cookie-gated
   icons use the view's WebKit data store and a separate store stays isolated.
   Use truthful 16/32-pixel declarations and vary success/failure completion
   order. Check equal-size DOM ties, native media matching, declared MIME hints,
   duplicate declarations, unavailable and unmatched metadata, and that a
   failed candidate cannot suppress a valid one. Confirm the private metadata
   query settles held native decisions once without delaying document completion
   indefinitely or emitting app evaluation results. Exercise metadata/data
   retirement at commit, process/view invalidation and close.
   For SVG, check public format qualification, native inferred/fractional sizes,
   exact straight-alpha pixels, native object/byte lifetime, original and
   normalized encoded limits, output pixels and normalized history retention.
   Include external-resource/profile controls and record synchronous conversion
   costs without calling measurements worst-case bounds. Post-load DOM or theme
   changes are outside this native capability; see
   [favicon limits](capabilities.md#favicons).

7. For accepted children, install an attached AppKit destination provider and
   drive creation through the public Runtime. Verify default and explicit
   denial, destination rollback, original blank and fresh POST children, named
   reuse, nested sources, `noopener`, redirects, cookies, cross-origin access
   restrictions and opener messaging. Exercise ordinary child controls,
   detach/reattach, a request from a detached source, and independent source
   and child close. Check that native close reports the correct handle once,
   rejects later commands, and releases the last container on an empty Runtime
   update. Confirm a file input still opens the open panel, a camera
   request still gets WebKit's prompt, and that root and child favicons still arrive on their own handles.

Record the final URL and title, the input results, the event order, and the
exact revision and OS in the pull request. This evidence covers macOS only.

### Profile copy proof

```sh
cargo run --locked --manifest-path examples/desktop-winit/Cargo.toml --bin profile-branch-proof -- prove
```

This proves that a closed Servo profile directory can be copied into two
branches that then diverge independently. It seeds a test cookie and a
`localStorage` value in a visible Servo window, shuts Servo down, snapshots the
profile, copies it twice, runs a visible and a headless Servo process at the
same time, and reopens each copy in a fresh process. A pass prints
`concurrent_authenticated=true`, `fresh_process_reopen=true`, and
`result=PASS`. It needs an interactive desktop session. It is a proof tool,
not a profile API, and does not cover IndexedDB.

### Windows and Linux

Compile check on a prepared machine:

```sh
cargo check --manifest-path examples/desktop-winit/Cargo.toml --locked
```

Manual check: serve the test pages, run `examples/desktop-winit`, and confirm
that the page renders and that resize, focus, URL, load, and close events
appear in the terminal. Windows has no framework adapter or shared GPU texture
export yet. For Servo through `desktop-winit` on Linux, ExplorerKit has not yet picked a
baseline X11 or Wayland setup, and dma-buf export does not exist.

## Android

These need the Android setup from [Get started](../getting-started.md#android-react-native-or-kotlin).

| Check | Command |
| --- | --- |
| Rust host crate | `cargo test --manifest-path crates/Cargo.toml -p explorerkit-host-android --locked` |
| Build and verify the AAR, then copy it into the package | `examples/react-native-app/android/gradlew -p examples/react-native-app/android :explorerkit-host-android:stageReactNativeExplorerKitReleaseAar` |
| React Native example build | `bun run --cwd examples/react-native-app build:android` |
| Shared Android module unit tests | `examples/react-native-app/android/gradlew -p examples/react-native-app/android :explorerkit-host-android:testDebugUnitTest` |
| React Native adapter unit tests | `bun run --cwd packages/react-native-explorerkit test:native:android` |
| Kotlin browser example build | `examples/react-native-app/android/gradlew -p examples/android-kotlin-browser :app:assembleDebug` |
| Bare Android example build | `examples/react-native-app/android/gradlew -p examples/android-native-example :app:assembleDebug` |

The React Native example and adapter tests use the staged AAR, so build it
first. The Kotlin and bare Android examples build the Rust library directly.

Manual checks on an arm64 device or emulator:

```sh
# React Native: the package's test app, with shortcuts to every test page
# (start Metro first: bun run --cwd packages/react-native-explorerkit/example start)
bun run --cwd packages/react-native-explorerkit example:android

# Kotlin browser example
adb install -r examples/android-kotlin-browser/app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n com.kepler.explorerkit.androidkotlinbrowser/com.kepler.explorerkit.androidexample.MainActivity

# Bare Android example
adb install -r examples/android-native-example/app/build/outputs/apk/debug/app-debug.apk
adb shell am start -n com.kepler.explorerkit.androidexample/.MainActivity

# Logs for both Kotlin examples
adb logcat -s ExplorerKitNativeExample NativeExplorerView ExampleFixtureServer
```

The Kotlin examples show a native toolbar, test page shortcuts, the Servo
view, and an event footer. Prompts use Android UI and resolve through the
shared Android host, not React Native. The bare example's README has a
step-by-step script for every prompt type.

## iOS

Release builds of the exact packed package (macOS with Xcode), from
`packages/react-native-explorerkit`:

```sh
node scripts/validate-packed-consumer.mjs --ios-only
```

This packs the package, installs that exact archive in a clean React Native
0.85 app outside the repository, and builds Release for device arm64,
simulator arm64, and simulator x86_64. It does not run the app. Each package
candidate still needs its own manual simulator run.

Manual simulator check with the package's test app, which has shortcuts to
every test page:

```sh
bun run --cwd packages/react-native-explorerkit example:fixtures:ios   # serves the test pages
bun run --cwd packages/react-native-explorerkit/example start          # Metro
(cd packages/react-native-explorerkit/example && bundle install)
bun run --cwd packages/react-native-explorerkit example:pods:ios
bun run --cwd packages/react-native-explorerkit example:ios
```

The pages should render through ExplorerKitFFI's `WKWebView`, and commands,
events, navigation policy, JavaScript evaluation, and dialogs should work. For
the no-handler defaults, run once with `onShouldStartLoadWithRequest` and
`onJavaScriptDialog` removed from the test app: page links navigate, an alert
completes, `confirm` returns false and `prompt` null, with no delay. Picker, permission,
and context-menu pages may load, but iOS does not support those prompts.

End-to-end flows ([Maestro](https://maestro.mobile.dev)) run against the same
test app:

```sh
bun run --cwd packages/react-native-explorerkit test:e2e:ios
```

The public example in `examples/react-native-app` is a plain browser. Use it
for a quick look, not for these checks.

### ExplorerKitFFI.xcframework (servo set)

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin  # once
distribution/apple/build-xcframework.sh servo
```

The script builds the `servo` `ExplorerKitFFI.xcframework` with the `servo`
feature only: one universal `macos-arm64_x86_64` slice in the
versioned macOS bundle, minimum macOS 14.0, SpiderMonkey built from source.
The slice gets the same platform checks as the iOS ones: exports on every
architecture, install name, system-only dependencies, platform and minimum
through `vtool`, no local paths after stripping, signature, and dSYM. Each
target's SpiderMonkey objects must carry the same platform and minimum. The
script then runs `macos_native_lifecycle.mm` against the packaged framework,
so it needs an interactive macOS session. The
private-API scan runs in report mode, and the slice has no privacy manifest.

It writes the release for the `ExplorerKitMacOSBinary` pod:
`ExplorerKit-apple-servo-VERSION.zip` (the XCFramework, licences, notices and
SBOM), its `-dSYM.zip`, the podspec, `manifest.json` and `SHA256SUMS`. The
debug symbols stay outside the XCFramework, because the pod downloads the whole
archive. `EXPLORERKIT_FRAMEWORK_ONLY=1` stops after the checked XCFramework,
which is what `EXPLORERKIT_BUILD_FROM_SOURCE=1` uses. The `servo` job of
`apple-xcframework.yml` runs the lints and the tests in every feature set,
builds this, and attests the release.

### ExplorerKitFFI.xcframework (system-webview set)

```sh
rustup target add aarch64-apple-ios aarch64-apple-ios-sim x86_64-apple-ios  # once
distribution/apple/build-xcframework.sh system-webview
```

The script builds the `system-webview` `ExplorerKitFFI.xcframework`: dynamic
framework slices `ios-arm64` and `ios-arm64_x86_64-simulator`, minimum iOS
15.1, with no Servo in the dependency tree. Each slice must export exactly the
twelve header functions on every architecture, link only system frameworks and
`/usr/lib`, report its platform and minimum OS through `vtool`, keep no local
paths after stripping, sign (ad hoc unless `EXPLORERKIT_CODESIGN_IDENTITY` names an
identity), and match its dSYM, which the XCFramework
carries. The SBOM covers the iOS Cargo graph only, and the header's SHA-256 is
in the evidence. With `EXPLORERKIT_IOS_SIMULATOR` set to a booted simulator,
the script runs the [ExplorerKitFFI (iOS)](#explorerkitffi-ios) simulator check
against the packaged simulator slice; the `apple-xcframework.yml` workflow does
this on the runner's first iPhone simulator. The workflow's artifact is not
attested and not for release. The React Native iOS pod vendors a local build of
this framework, staged without its debug symbols by
`packages/react-native-explorerkit/scripts/stage-ios-xcframework.sh`.

The 28-step check has passed on iOS 17.5 and 27.2 simulators. iOS 15.1 to 17.4
is untested, as no older simulator runtime is installed. The `x86_64` simulator
architecture is link-verified only: it is built and checked, but the check runs
the `arm64` simulator architecture.

Each iOS slice carries `distribution/apple/PrivacyInfo.xcprivacy`. The script
fails when an iOS slice calls a required-reason API the manifest does not declare,
or declares one it does not call, and writes the categories it found to the
evidence. Today that is the file timestamp category: `fstat`, called by the Rust
standard library's backtrace symbolizer.

Each iOS slice also passes `distribution/apple/scan-private-api.mjs`; the macOS
slice runs it too, but only reports. It fails on:
an Objective-C selector or class name starting with `_` (objc2 keeps selector
names as C strings, so it reads `__cstring` too); a string naming `UIWebView`
or a private framework path; a linked private class; a dependency outside
system frameworks and `/usr/lib`; an undefined symbol the SDK's public stub for
that library does not export; and a call to `dlopen` or `dlsym`. It is not App
Store validation: it finds these shapes, not every name Apple treats as
private. `scan-private-api.test.mjs` checks the rules and plants a private
selector, a `UIWebView` string and a `dlsym` call, each of which must fail. The
scan and the privacy check protect App Store review of apps that embed the
framework; the distribution scripts own them. Rerun the script after changing
the FFI crate, the iOS host, the shared Apple WebKit core, or their
dependencies.

## React Native on macOS (prototype)

```sh
bun run --cwd packages/react-native-explorerkit typecheck
bun run --cwd packages/react-native-explorerkit prepare
bun test packages/react-native-explorerkit/src/__tests__/macos-fabric-source-routing.test.ts

# Needs a prepared macOS Servo, Xcode, and CocoaPods setup and a clean checkout
EXPLORERKIT_BUILD_FROM_SOURCE=1 EXPLORERKIT_SOURCE_DIR="$PWD" \
  bun run --cwd examples/react-native-macos-app pods:macos
```

Then start Metro with `bun run --cwd examples/react-native-macos-app start`
and launch with `bun run --cwd examples/react-native-macos-app macos`. Check
rendering, resize, scroll, pointer input, focus and text input, navigation
commands, view recycling, and events. The universal framework build needs a
lot of temporary disk space. Passing this check does not make the macOS
adapter supported.

> [!NOTE]
> `ExplorerView.tsx` currently throws on any platform other than Android and iOS,
> and React Native macOS reports its platform as `macos`. Confirm the example
> still renders before relying on this check.

## Adding a new check

Add a check to this page only when a real feature and test page exist for it.
A tracked check must name the guarantee it protects, the layer that owns it,
and when it must run again. One-off proof scripts belong in the pull request,
not in the repository. See [CONTRIBUTING.md](../../CONTRIBUTING.md#keep-proof-tools-temporary).
