# Surfaces: where pages are drawn

A **surface** is the place Servo draws a page: a native window, a child view
inside your layout, or an offscreen buffer you composite yourself. Your app
owns the surface. ExplorerKit borrows it, draws into it, and gives it back.

This page explains the surface types, how to attach and detach them, and the
rules for running several views and shutting down. It applies to native Rust
apps that use the `explorerkit` crate. The Android host has its own
implementation with the same attach and detach rules, but it does not use
these Rust types.

## The contract in one table

| Your app owns | ExplorerKit owns |
| --- | --- |
| Top-level windows, menus, tabs, and chrome | The Servo web view and its delegate |
| Layout: where the page appears and how big it is | Rendering into the surface you provide |
| The event loop, and when to call ExplorerKit | Turning Servo's requests into ExplorerKit events |
| Hit testing, and which input reaches the page | Request IDs and pending state for page prompts |
| The UI for dialogs, menus, and pickers | Checking that answers to prompts are valid |

ExplorerKit never creates top-level windows, menus, or tabs, and never runs your
event loop. A whole-window web view is just the case where your layout slot is
the entire window.

## Building blocks

These types come from the `explorerkit-host` crate and are re-exported by
`explorerkit::surface`:

| Type | What it is |
| --- | --- |
| `HostSurface` | Your name for a layout slot or native surface, such as `"main"`. |
| `SurfaceViewport` | Where the slot is, how big it is, and the display scale. |
| `SurfaceTarget` | What to draw into: a `NativeSurface` or an `OffscreenSurface`. |
| `SurfaceDelegate` | The trait you implement so ExplorerKit can ask for targets and hand you frames. |
| `SurfaceFrameInfo` | Viewport and mode details for a painted frame. |

`SurfaceDelegate` has four callbacks. Only the first is required:

- `render_target`: return the target for a surface when it is first attached.
- `update_render_target`: return the target again after it or the viewport
  changes. By default it calls `render_target`.
- `before_update`: runs before each round of Servo work.
- `present_frame`: called when Servo has a new frame. By default it presents
  the frame.

The facade's `SurfaceFrame` also exposes frame details and optional CPU
readback.

## Surface types

### Native surface

`NativeSurface` borrows a native display handle and window handle (from
[`raw-window-handle`](https://docs.rs/raw-window-handle)). Servo renders and
presents directly into that window or child view. Your app keeps the handles
valid while the surface is attached, and keeps owning the window, its
placement, input routing, and the event loop.

This is the path for whole-window `winit` apps and AppKit child views on
macOS.

On macOS, `explorerkit::surface::macos::AppKitChildSurface` creates and
updates a child `NSView` for one slot in your layout. You give it the parent
view, the slot's bounds, and the scale factor. The GPUI example uses it.

### Offscreen surface with CPU readback

`OffscreenSurface::new(parent, parent_size)` renders into a framebuffer that
belongs to a parent native context. Read the pixels with
`SurfaceFrame::read_rgba` and draw them into your layout. This is good for
proofs, screenshots, and compatibility. It copies pixels through the CPU, so
it is not a zero-copy path.

### Exportable GPU frames (macOS)

`OffscreenSurface::exportable()` gives each web view a small pool of GPU
surfaces. `SurfaceFrame::take_gpu_frame()` hands you a `GpuFrame`: an opaque
32BGRA `CVPixelBuffer` backed by an IOSurface, with no CPU copy. Its
`GpuFrameInfo` names the web view, size generation, pool slot, frame number,
and exact pixel size. The image is vertically flipped as in OpenGL, so a Metal
renderer flips it when sampling.

The pool has three slots:

- If you hold all three, ExplorerKit waits to paint rather than overwrite a
  frame you are still using.
- Each frame comes with a one-shot `GpuFrameCompletion` that you may send to
  another thread. Call it after your last GPU read of that frame.
- If you drop a completion without calling it, that slot is never reused. Its
  IOSurface stays allocated until the app exits. This trades a small leak for
  never reading freed memory.

For exportable targets, viewport size is in logical points, and ExplorerKit
allocates `size × scale` pixels. Native and CPU-readback targets still use
physical pixel sizes.

The exported frame types live under `explorerkit::surface::macos` on purpose.
Windows shared textures and Linux dma-buf would be separate platform types
that reuse the same offscreen target and completion rules.

## Attaching and detaching

- Create a web view before you attach a surface to it.
- A web view has at most one surface at a time.
- For an app-created view, the first attach creates the Servo view. An
  [adopted native child](runtime.md#popups-and-new-windows) already exists;
  attachment uses that same document and rendering context. Later attaches
  reuse the view, so the page, history, and controller state survive.
- Send the viewport's position, size, and scale together, before the next
  update.
- Detaching removes the render target but keeps the web view alive, so you can
  attach it again later.
- If your layout collapses to zero size, don't attach yet, or detach until the
  slot has a real size.

Adopted Servo children have their own exportable GPU context. Attach them to
`OffscreenSurface::exportable()`; other target kinds return an error. Each
frame names the child's handle. Moving the child to another slot means
detaching and reattaching the same view, without loading the page again.

On macOS, a [system web view](../reference/macos-system-webview.md) keeps a
ExplorerKit-owned container view while detached. Reattaching moves that
container, with the same browser view inside, under the new parent you
provide. Focus and blur requests made while detached are replayed after
reattach.

## The update loop

Your event loop drives ExplorerKit:

1. Call `Runtime::perform_updates(view)`, or `Runtime::perform_all_updates()`
   when you have several views.
2. ExplorerKit runs `before_update`, lets Servo do its work, paints if Servo
   asked to, and calls `present_frame`.
3. Call `Runtime::drain_events()` and update your UI from the events.

The waker you pass in `SurfaceHostOptions` is called when Servo needs another
update or a macOS system web view changes native state or queues a result,
including child creation and closure. Schedule a later update on the owning thread, then drain
events; do not call back into the runtime synchronously from the waker. A single
wake can cover several results, and an extra wake can have no remaining work.
System URL, navigation availability and favicon history no longer need periodic
collection. Loading-only changes also wake the runtime, but may produce no tagged
event. Before applying a loading-dependent UI batch, sample
`Runtime::system_webview_is_loading` for each live system view whose loading UI
the app tracks. The waker identifies the runtime, not the changed view. Discard
those samples after submitting a new navigation command; an old Complete event
must not override the current native loading flag.

Keep servicing explicit commands, attachment/layout, the AppKit loop and the
app's own input, presentation and animation work. These notifications do not
make the whole update loop timerless or change Servo's animation pacing.

Input works the same way. Your app hit-tests its own layout, then sends
pointer, wheel, keyboard, IME, and focus events that belong to the page as
`HostInputEvent`s, with coordinates relative to the slot. App shortcuts can
handle events first.

## Several views at once

One `Runtime<SurfaceHost<_>>` can own many independent web views:

- Create several `WebViewHandle`s and attach a different `HostSurface` to
  each. Your `SurfaceDelegate` picks the target by `HostSurface` name.
- Each view has its own Servo `WebView`, delegate state, events, and render
  target, all on one shared engine. You don't need a popup or an opener page
  to create a view.
- Call `perform_all_updates` from your loop. One Servo step can call any
  view's delegate, so all views must be serviced.
- `RuntimeError::WebView` names the view that failed; the other views' events
  are still available from `drain_events`. `RuntimeError::Host` means the
  whole host failed.

In ExplorerKitFFI one runtime holds many views by handle, and a failed view
leaves its siblings working. One runtime per process owns Servo: the first to
attach a Servo view. System web views have no such limit. The React
Native macOS adapter keeps one runtime for the process and creates a view on
it for each `<ExplorerView>`, so several `<ExplorerView>`s can be on screen at
once. It creates the runtime for the first view and destroys it after the last.
Every wake updates the runtime once, and each event goes to the view that it
names; events for a view that is already gone are dropped. A failed view
resets only itself and is created again on its next layout. A panic retires
the runtime, so every view resets. A page that closed itself stays blank
through a sibling's reset. At process exit the runtime is not destroyed, as
before.

## Closing views and shutting down

Your app decides how long the engine lives. ExplorerKit does not watch your
windows and never shuts the engine down on its own, even when the last view
closes. You can keep the runtime alive with zero views and create new ones
later.

- `Runtime::destroy_webview(view)` detaches and closes one view, invalidates
  its handle, and drops its queued events. Other views keep working. While you
  still hold an exportable view's GPU frames, destroy fails and the view stays
  registered. Complete the frames, then retry. If you dropped a frame's
  `GpuFrameCompletion` without calling it, that frame is never released, so
  destroy keeps failing until the host is dropped. A Servo view whose detach
  fails for any other reason is released anyway. Its handle is invalidated,
  and destroy returns the detach error, which `HostError::is_view_released`
  marks.
- A successful native `window.close()` retires that view immediately and
  reports `Closed`, even with an exported frame outstanding. The frame keeps
  its IOSurface alive independently; complete it after the last GPU read as
  usual. The closed document no longer receives commands or produces frames.
- Dropping the host normally releases its engine connection after it closes
  all views. A later host in the same process can reuse the engine.
- `Runtime::shutdown()` consumes the runtime, attempts to close its views, and
  requests final engine shutdown. Servo cannot restart in the same process.
  Call it on the thread that owns the engine, before you destroy native parent
  windows or logging. It attempts the other views and host cleanup even if one
  detach fails, and returns the first error if cleanup returns. A runtime with
  no attached surfaces can also retire an engine left behind by an earlier,
  dropped host. It cannot shut down another live host's engine.

Always destroy or detach a view's renderer before you remove its native view
or close its parent window.

### Final process exit when Servo shutdown stalls

Shutdown is synchronous. ExplorerKit provides no shutdown timeout or separate
notification that Servo has finished writing the profile. In the pinned Servo
release, a SharedWorker can remain alive after its view closes and block final
JavaScript engine destruction. Servo's native shutdown is triggered by
[dropping its last engine handle](https://github.com/servo/servo/blob/c78d2c206f80a1c8b67eefa97f773bba513205d3/components/servo/servo.rs#L877).
Closing views or waiting longer before that drop does not supply the missing
worker termination.

For an app that has committed to exiting the **whole process**, a host-owned
deadline can keep this wait from preventing quit or restart:

1. Finish the app saves, update installation and relaunch-helper preparation
   that must precede exit. Complete outstanding consumer GPU work before
   releasing its producer surfaces.
2. Arm the app's exit deadline on an independent thread before entering any
   potentially blocking engine teardown. A UI timer or another queued quit
   callback cannot run while the owning thread is blocked.
3. Call `Runtime::shutdown()` on the engine's owning thread, keeping native
   parents and logging alive during the attempt. Move neither Servo nor its
   destructor to the deadline thread.
4. If shutdown returns, continue normal termination. Keep the deadline armed
   for any remaining exit path it must cover. If the deadline expires, the
   host performs its chosen terminal process exit without waiting for that
   thread to return.

The host owns this decision; ExplorerKit never terminates the app for it. On
macOS, a terminal fallback such as
[`_exit`](https://developer.apple.com/library/archive/documentation/System/Conceptual/ManPages_iPhoneOS/man2/_exit.2.html)
bypasses normal exit handlers. Rust's
[`process::exit`](https://doc.rust-lang.org/std/process/fn.exit.html) skips stack
destructors but still runs C and platform exit handlers. Ordinary drop or
forgetting the public runtime leaves ExplorerKit's separate thread-local
engine owner, so neither alone establishes how the final process exits.

Attempting native shutdown gives Servo's normal cookie/profile exit writes an
opportunity to run. Bypassing engine drop entirely skips that work. A deadline
is a time budget, not a profile-write receipt: at expiry it can interrupt
unfinished saves, worker operations, buffered output or cleanup. Choose the
budget for your app and validate quit/reopen with its profile and saved state;
a single proof duration is not a recommended timeout.

The checked host pattern is limited to macOS and the
[pinned Servo release](../reference/dependencies.md#servo-version). It bounds
whole-process exit; it does not establish successful in-process cleanup,
Servo restart in the same process, WebKit behavior or a consumer app's actual
update and relaunch sequence. Validate those app-specific steps separately.

Not covered yet: native clipping, stacking, and hide/show of embedded views.

## Related

- [Runtime and views](runtime.md): the engine, threads, and profiles.
- [Desktop guide](../platforms/desktop.md): the `winit` and GPUI examples.
- [Testing and validation](../reference/testing.md#desktop): checks for these rules.
