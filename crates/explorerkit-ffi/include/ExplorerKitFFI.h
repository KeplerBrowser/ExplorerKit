#pragma once

#include <stddef.h>
#include <stdint.h>

#if defined(__APPLE__)
#include <TargetConditionals.h>
#endif

#if defined(__APPLE__) && \
    (TARGET_OS_OSX || (TARGET_OS_IOS && !TARGET_OS_MACCATALYST))

/*
 * The version of the contract this header describes. Bump it on any change to
 * the ABI or to documented semantics, so an adapter that asserts the value it
 * was written against stops compiling instead of misbehaving.
 */
#define EXPLORERKIT_FFI_CONTRACT 3

#ifdef __cplusplus
extern "C" {
#endif

/*
 * ExplorerKitFFI is package-private glue for ExplorerKit's native adapters,
 * not a public C SDK. Every build shares this header; each compiles in a set
 * of engines, and the app asks for an engine per view; one runtime can hold
 * views of every engine its build has.
 *
 * Handles. A runtime holds many views. Runtime and view handles come from one
 * process-wide counter: they are never reused, 0 means none, and they stay at
 * or below 2^53 - 1 so they survive JSON and JavaScript numbers. When the
 * counter is spent, calls that need a handle return RUNTIME_ERROR. A view call
 * takes only the view handle. A handle of the wrong kind, or one that was
 * destroyed, closed or retired, is STALE_HANDLE.
 *
 * Threads. Every function except explorerkit_ffi_bytes_free and
 * explorerkit_ffi_copy_last_error must run on the main thread; elsewhere it
 * returns WRONG_THREAD before looking at its handle and changes nothing. Calls
 * do not nest: a call made while another is running returns BUSY and changes
 * nothing.
 *
 * Wake. The wake callback may run on any thread, including on the main thread
 * inside any boundary call. It must never call this boundary. It only schedules
 * asynchronous main-thread work that calls explorerkit_ffi_runtime_update. Its
 * context must stay valid until explorerkit_ffi_runtime_destroy returns or a
 * PANIC retires the runtime; both wait for a wake already running, and no wake
 * starts afterwards. Callbacks must return normally: never throw a C++ or
 * Objective-C exception, unwind or longjmp across this boundary.
 *
 * Errors. A failure other than PANIC never consumes a runtime. A failed
 * attach, viewport update or detach that the host reports makes that view
 * VIEW_FAILED: after that only explorerkit_ffi_view_destroy is valid for it,
 * and its siblings are unaffected. A PANIC in an accepted call retires the whole runtime: its wake
 * stops and every handle it held becomes stale. After a non-OK status,
 * explorerkit_ffi_copy_last_error describes the failure.
 *
 * Servo. One runtime per process owns Servo: the first runtime that tries to
 * attach a Servo view, until it is destroyed. Another runtime's attach of a
 * Servo view returns RUNTIME_ERROR and leaves its view usable. Create sibling
 * Servo views in the owning runtime. System web views have no such limit.
 */

typedef uint32_t ExplorerKitFFIStatus;
enum {
  EXPLORERKIT_FFI_OK = 0,
  EXPLORERKIT_FFI_INVALID_ARGUMENT = 1,
  EXPLORERKIT_FFI_STALE_HANDLE = 2,
  EXPLORERKIT_FFI_WRONG_THREAD = 3,
  EXPLORERKIT_FFI_BUSY = 4,
  EXPLORERKIT_FFI_UNSUPPORTED = 5,
  EXPLORERKIT_FFI_VIEW_FAILED = 6,
  EXPLORERKIT_FFI_RUNTIME_ERROR = 7,
  EXPLORERKIT_FFI_PANIC = 8,
};

typedef uint64_t ExplorerKitFFIRuntime;
typedef uint64_t ExplorerKitFFIView;

/* Engines. An engine not compiled into the build returns UNSUPPORTED. */
typedef uint32_t ExplorerKitFFIEngine;
enum {
  /* Servo. Servo does not build for iOS yet. */
  EXPLORERKIT_FFI_ENGINE_SERVO = 1,
  /* The system web view: WebKit on macOS and iOS. */
  EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW = 2,
};

/* Maximum size of a complete ControllerCommand v1 JSON envelope: 1 MiB. */
#define EXPLORERKIT_FFI_MAX_COMMAND_BYTES ((size_t)1048576)

#ifdef __cplusplus
typedef void (*ExplorerKitFFIWakeCallback)(
    void *context, ExplorerKitFFIRuntime runtime) noexcept;
#else
typedef void (*ExplorerKitFFIWakeCallback)(void *context,
                                           ExplorerKitFFIRuntime runtime);
#endif

/*
 * Viewport x/y/width/height and pointer x/y are child-view-local physical
 * pixels with a top-left origin; +x is right and +y is down. They are never
 * parent, window, screen, point or logical-DPI coordinates. Adapters own local
 * point conversion, Y flipping and backing-scale conversion. width and height
 * must be nonzero and scale_factor finite and positive.
 */
typedef struct ExplorerKitFFIViewport {
  int32_t x;
  int32_t y;
  uint32_t width;
  uint32_t height;
  float scale_factor;
} ExplorerKitFFIViewport;

enum {
  EXPLORERKIT_FFI_INPUT_POINTER_MOVE = 0,
  EXPLORERKIT_FFI_INPUT_POINTER_BUTTON = 1,
  EXPLORERKIT_FFI_INPUT_POINTER_WHEEL = 2,
  EXPLORERKIT_FFI_INPUT_POINTER_LEAVE = 3,
  EXPLORERKIT_FFI_INPUT_KEYBOARD = 4,
  EXPLORERKIT_FFI_INPUT_IME_COMMIT = 5,
  EXPLORERKIT_FFI_INPUT_FOCUS = 6,
};

enum {
  EXPLORERKIT_FFI_RELEASED = 0,
  EXPLORERKIT_FFI_PRESSED = 1,
  EXPLORERKIT_FFI_SCROLL_LINES = 0,
  EXPLORERKIT_FFI_SCROLL_PIXELS = 1,
};

enum {
  EXPLORERKIT_FFI_BUTTON_PRIMARY = 0,
  EXPLORERKIT_FFI_BUTTON_SECONDARY = 1,
  EXPLORERKIT_FFI_BUTTON_MIDDLE = 2,
  EXPLORERKIT_FFI_BUTTON_BACK = 3,
  EXPLORERKIT_FFI_BUTTON_FORWARD = 4,
  EXPLORERKIT_FFI_BUTTON_OTHER = 5,
};

enum {
  EXPLORERKIT_FFI_KEY_CHARACTER = 0,
  EXPLORERKIT_FFI_KEY_NAMED = 1,
};

enum {
  EXPLORERKIT_FFI_KEY_BACKSPACE = 0,
  EXPLORERKIT_FFI_KEY_DELETE = 1,
  EXPLORERKIT_FFI_KEY_ENTER = 2,
  EXPLORERKIT_FFI_KEY_TAB = 3,
  EXPLORERKIT_FFI_KEY_ESCAPE = 4,
  EXPLORERKIT_FFI_KEY_SPACE = 5,
  EXPLORERKIT_FFI_KEY_ARROW_LEFT = 6,
  EXPLORERKIT_FFI_KEY_ARROW_RIGHT = 7,
  EXPLORERKIT_FFI_KEY_ARROW_UP = 8,
  EXPLORERKIT_FFI_KEY_ARROW_DOWN = 9,
};

/*
 * For pointer buttons, button_kind names a button and button_code is zero, or
 * button_kind is BUTTON_OTHER and button_code fits uint16_t. For keyboard
 * input, key_kind selects either non-empty UTF-8 text with key_code zero, or a
 * named key_code with text NULL. With SCROLL_PIXELS, delta_x/delta_y are
 * signed physical-pixel distances in the viewport axes; the boundary forwards
 * them without scaling or inversion. repeat, is_composing and is_focused are 0
 * or 1.
 */
typedef struct ExplorerKitFFIInput {
  uint32_t kind;
  float x;
  float y;
  double delta_x;
  double delta_y;
  uint32_t button_kind;
  uint32_t button_code;
  uint32_t action;
  uint32_t scroll_mode;
  uint32_t key_kind;
  uint32_t key_code;
  const char *text;
  uint8_t repeat;
  uint8_t is_composing;
  uint8_t is_focused;
} ExplorerKitFFIInput;

/*
 * Creates a runtime. store_id chooses the system web views' WebKit website
 * data store; Servo views ignore it. NULL selects WebKit's default persistent
 * store, which every WebKit view in the app shares; site-data capture is
 * unavailable for it. Otherwise store_id names 16 bytes of store identity: the
 * app's named store on macOS and on iOS 17 and later. Before iOS 17 those views
 * use the default persistent store. Any 16 bytes are accepted, but WebKit
 * reserves the all-zero and 00...01 identifiers: on macOS a runtime created
 * with one hosts only Servo views (see explorerkit_ffi_view_create), and on
 * iOS 17 and later its system web views fail at attach with VIEW_FAILED. wake
 * may be NULL. Writes 0 to *out_runtime on failure.
 */
ExplorerKitFFIStatus explorerkit_ffi_runtime_create(
    ExplorerKitFFIWakeCallback wake, void *context, const uint8_t store_id[16],
    ExplorerKitFFIRuntime *out_runtime);

/*
 * Updates every view in the runtime, then returns their events as one owned
 * UTF-8 JSON array, not NUL-terminated:
 *   [{"view":<view handle>,"event":{"name":...,"payload":{...}}}, ...]
 * Each event is the shared host-event bridge encoding. Favicon events are
 * left out. Every view reports navigationStateChanged: a Servo view after
 * each historyChanged, a system web view when its back or forward state
 * changes.
 * On OK and on RUNTIME_ERROR, *out_bytes and *out_length hold the array;
 * free it with explorerkit_ffi_bytes_free. RUNTIME_ERROR reports a failed
 * update, but the array still carries every event drained, and events not
 * drained stay queued for a later update. On other statuses *out_bytes is
 * NULL and *out_length 0.
 * A closed event retires its view: its handle is stale after this call. A
 * destroyed view's teardown receipts, such as simpleDialogDismissed, arrive in
 * the next update under its old handle.
 */
ExplorerKitFFIStatus explorerkit_ffi_runtime_update(
    ExplorerKitFFIRuntime runtime, uint8_t **out_bytes, size_t *out_length);

/*
 * Stops the wake and waits for one already running, then detaches and drops
 * every view and the runtime. Every parent view is released before this
 * returns. The
 * runtime handle and its view handles are stale afterwards.
 */
ExplorerKitFFIStatus explorerkit_ffi_runtime_destroy(
    ExplorerKitFFIRuntime runtime);

/*
 * Frees an array from explorerkit_ffi_runtime_update. Any thread; NULL is a
 * no-op.
 */
void explorerkit_ffi_bytes_free(uint8_t *bytes, size_t length);

/*
 * Copies this thread's last error message as NUL-terminated UTF-8, truncated
 * on a character boundary to at most capacity - 1 bytes, and returns its full
 * length without the NUL. Any
 * thread. Meaningful only after a non-OK status on this thread. buffer may be
 * NULL to read the length.
 */
size_t explorerkit_ffi_copy_last_error(char *buffer, size_t capacity);

/*
 * Creates a detached view. There is no default engine. Writes 0 to *out_view
 * on failure. An unknown engine returns INVALID_ARGUMENT, then an engine not
 * compiled into the build UNSUPPORTED. On macOS a system web view in a runtime
 * whose non-NULL store_id WebKit reserves returns INVALID_ARGUMENT.
 */
ExplorerKitFFIStatus explorerkit_ffi_view_create(ExplorerKitFFIRuntime runtime,
                                                 ExplorerKitFFIEngine engine,
                                                 ExplorerKitFFIView *out_view);

/*
 * Attaches the view to parent, an NSView * on macOS or a UIView * on iOS. The
 * boundary retains parent from a successful attach until a detach or destroy
 * of the view, a closed event, or the runtime's destroy or retirement. After
 * VIEW_FAILED it may keep parent until the view is destroyed. Any other
 * failure does not retain it. Detach when the parent leaves its window, not in
 * its deinit or dealloc. An attached view returns INVALID_ARGUMENT.
 */
ExplorerKitFFIStatus explorerkit_ffi_view_attach(
    ExplorerKitFFIView view, void *parent, ExplorerKitFFIViewport viewport);

/* A view that is not attached returns RUNTIME_ERROR and stays usable. */
ExplorerKitFFIStatus explorerkit_ffi_view_update_viewport(
    ExplorerKitFFIView view, ExplorerKitFFIViewport viewport);

/* Detaching a view that is not attached is OK. */
ExplorerKitFFIStatus explorerkit_ffi_view_detach(ExplorerKitFFIView view);

/*
 * Dispatches one opaque ControllerCommand v1 JSON envelope: browser commands
 * and the answers to navigationRequested and simpleDialogRequested
 * (resolveNavigationRequest, resolveSimpleDialog). command is a borrowed byte
 * slice of 1 to EXPLORERKIT_FFI_MAX_COMMAND_BYTES UTF-8 bytes, valid for the
 * call and not NUL-terminated. Rust owns the schema; adapters must not parse
 * it. Unanswered prompts stay pending: there are no timers or default answers.
 */
ExplorerKitFFIStatus explorerkit_ffi_view_dispatch_command(
    ExplorerKitFFIView view, const uint8_t *command, size_t command_length);

/*
 * Dispatches one input event to a Servo view. System web views take native
 * AppKit or UIKit input: a valid event returns UNSUPPORTED for them, and an
 * invalid one INVALID_ARGUMENT, as for Servo views.
 */
ExplorerKitFFIStatus explorerkit_ffi_view_dispatch_input(
    ExplorerKitFFIView view, ExplorerKitFFIInput input);

/*
 * Destroys the view, failed or not; its handle is stale on OK. Destroying a
 * Servo view fails only while GPU frames are held.
 */
ExplorerKitFFIStatus explorerkit_ffi_view_destroy(ExplorerKitFFIView view);

#ifdef __cplusplus
}
#endif

#endif
