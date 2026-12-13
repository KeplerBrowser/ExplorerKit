#import <AppKit/AppKit.h>

#include "ExplorerKitFFI.h"

#include <array>
#include <cmath>
#include <chrono>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <thread>
#include <utility>

static_assert(EXPLORERKIT_FFI_CONTRACT == 3);

@interface ExplorerKitLifecycleView : NSView
@end

@implementation ExplorerKitLifecycleView
- (BOOL)isFlipped
{
  return YES;
}
@end

namespace {

void wake_callback(void *, ExplorerKitFFIRuntime) noexcept {}

// With EXPLORERKIT_FFI_EVENT_TRANSCRIPT set to a file path, every update's
// events are appended to it, one batch per line after the running case's name.
const char *current_case = "";

void record_events(const std::uint8_t *bytes, std::size_t length) {
  const char *path = std::getenv("EXPLORERKIT_FFI_EVENT_TRANSCRIPT");
  if (path == nullptr || length <= 2) {
    return;
  }
  if (FILE *file = std::fopen(path, "a")) {
    std::fprintf(file, "%s\t%.*s\n", current_case, static_cast<int>(length),
                 reinterpret_cast<const char *>(bytes));
    std::fclose(file);
  }
}

// WebKit reserves the all-zero and 00...01 identifiers, so system views need
// another one.
constexpr std::array<std::uint8_t, 16> store_id{0x42, 0x42, 0x42, 0x42,
                                                0x42, 0x42, 0x42, 0x42,
                                                0x42, 0x42, 0x42, 0x42,
                                                0x42, 0x42, 0x42, 0x42};

bool expect_status(const char *operation, ExplorerKitFFIStatus actual,
                   ExplorerKitFFIStatus expected) {
  if (actual == expected) {
    return true;
  }
  char error[512] = {};
  explorerkit_ffi_copy_last_error(error, sizeof error);
  std::fprintf(stderr, "%s: expected status %u, got %u: %s\n", operation,
               expected, actual, error);
  return false;
}

// The view parameters are unretained so that reading the count does not
// change it.
bool expect_retain_count(const char *operation,
                         __unsafe_unretained NSView *view, CFIndex expected) {
  const CFIndex actual = CFGetRetainCount((__bridge CFTypeRef)view);
  if (actual == expected) {
    return true;
  }
  std::fprintf(stderr, "%s: expected retain count %ld, got %ld\n", operation,
               static_cast<long>(expected), static_cast<long>(actual));
  return false;
}

// Servo's surface holds the parent too while attached, so attach is checked
// as a rise in the retain count.
bool expect_retained(const char *operation, __unsafe_unretained NSView *view,
                     CFIndex unretained) {
  const CFIndex actual = CFGetRetainCount((__bridge CFTypeRef)view);
  if (actual > unretained) {
    return true;
  }
  std::fprintf(stderr, "%s: expected retain count above %ld, got %ld\n",
               operation, static_cast<long>(unretained),
               static_cast<long>(actual));
  return false;
}

bool dispatch_input(ExplorerKitFFIView view, const char *operation,
                    ExplorerKitFFIInput input) {
  return expect_status(operation,
                       explorerkit_ffi_view_dispatch_input(view, input),
                       EXPLORERKIT_FFI_OK);
}

bool dispatch_command(ExplorerKitFFIView view, const char *operation,
                      const char *command) {
  return expect_status(
      operation,
      explorerkit_ffi_view_dispatch_command(
          view, reinterpret_cast<const std::uint8_t *>(command),
          std::strlen(command)),
      EXPLORERKIT_FFI_OK);
}

// True when `events` holds a urlChanged event from `view` that names `url`.
bool reported_navigation(const std::string &events, ExplorerKitFFIView view,
                         const char *url) {
  const std::string view_prefix =
      "{\"view\":" + std::to_string(view) + ",\"event\":{\"name\":\"urlChanged\"";
  for (std::size_t event = events.find(view_prefix); event != std::string::npos;
       event = events.find(view_prefix, event + 1)) {
    const std::size_t next = events.find("{\"view\":", event + 1);
    if (events.substr(event, next - event).find(url) != std::string::npos) {
      return true;
    }
  }
  return false;
}

// Updates the runtime until every view has reported its own navigation, and
// returns every event seen on the way.
bool await_navigations(
    ExplorerKitFFIRuntime runtime,
    std::initializer_list<std::pair<ExplorerKitFFIView, const char *>> expected,
    std::string *seen = nullptr) {
  std::string events;
  const auto deadline =
      std::chrono::steady_clock::now() + std::chrono::seconds(10);
  while (std::chrono::steady_clock::now() < deadline) {
    std::uint8_t *bytes = nullptr;
    std::size_t length = 0;
    if (!expect_status("update",
                       explorerkit_ffi_runtime_update(runtime, &bytes, &length),
                       EXPLORERKIT_FFI_OK)) {
      explorerkit_ffi_bytes_free(bytes, length);
      return false;
    }
    events.append(reinterpret_cast<const char *>(bytes), length);
    record_events(bytes, length);
    explorerkit_ffi_bytes_free(bytes, length);
    bool all_reported = true;
    for (const auto &[view, url] : expected) {
      all_reported = all_reported && reported_navigation(events, view, url);
    }
    if (all_reported) {
      if (seen != nullptr) {
        *seen = events;
      }
      return true;
    }
    std::this_thread::sleep_for(std::chrono::milliseconds(1));
  }
  return false;
}

bool await_navigation(ExplorerKitFFIRuntime runtime, ExplorerKitFFIView view,
                      const char *url) {
  return await_navigations(runtime, {{view, url}});
}

NSPoint child_local_physical_point(NSView *child, NSPoint parent_point,
                                   CGFloat scale_factor) {
  const NSPoint local = [child convertPoint:parent_point
                                   fromView:[child superview]];
  return NSMakePoint(local.x * scale_factor, local.y * scale_factor);
}

bool create_runtime_and_view(ExplorerKitFFIRuntime *runtime,
                             ExplorerKitFFIView *view) {
  return expect_status("create runtime",
                       explorerkit_ffi_runtime_create(wake_callback, nullptr,
                                                      store_id.data(), runtime),
                       EXPLORERKIT_FFI_OK) &&
         expect_status("create view",
                       explorerkit_ffi_view_create(
                           *runtime, EXPLORERKIT_FFI_ENGINE_SERVO, view),
                       EXPLORERKIT_FFI_OK);
}

bool run_lifecycle(NSView *child) {
  current_case = "servo-lifecycle";
  const NSPoint pointer =
      child_local_physical_point(child, NSMakePoint(30.0, 210.0), 2.0);
  if (std::abs(pointer.x - 20.0) > 0.01 ||
      std::abs(pointer.y - 120.0) > 0.01) {
    std::fprintf(stderr, "AppKit top-left physical conversion failed\n");
    return false;
  }

  ExplorerKitFFIRuntime runtime = 0;
  ExplorerKitFFIView view = 0;
  if (!create_runtime_and_view(&runtime, &view) ||
      !dispatch_command(
          view, "first detached navigation",
          R"({"version":1,"command":"loadUrl","url":"data:text/html,%3Ctitle%3EFirst%3C/title%3Efirst-lifecycle"})")) {
    return false;
  }

  void *parent = (__bridge void *)child;
  const CFIndex unretained = CFGetRetainCount((__bridge CFTypeRef)child);
  const ExplorerKitFFIViewport initial{40, 60, 640, 480, 2.0F};
  // AppKit and Servo autorelease their own retains of the parent, so the
  // exact counts are read after draining them.
  @autoreleasepool {
    if (!expect_status("attach",
                       explorerkit_ffi_view_attach(view, parent, initial),
                       EXPLORERKIT_FFI_OK) ||
        !expect_retained("attach retains the parent", child, unretained)) {
      return false;
    }
    if (!await_navigation(runtime, view, "first-lifecycle")) {
      std::fprintf(stderr, "first navigation did not complete\n");
      return false;
    }

    const ExplorerKitFFIViewport resized{24, 36, 600, 400, 2.0F};
    if (!expect_status("resize",
                       explorerkit_ffi_view_update_viewport(view, resized),
                       EXPLORERKIT_FFI_OK)) {
      return false;
    }

    ExplorerKitFFIInput moved{};
    moved.kind = EXPLORERKIT_FFI_INPUT_POINTER_MOVE;
    moved.x = static_cast<float>(pointer.x);
    moved.y = static_cast<float>(pointer.y);
    if (!dispatch_input(view, "pointer", moved)) {
      return false;
    }

    ExplorerKitFFIInput button = moved;
    button.kind = EXPLORERKIT_FFI_INPUT_POINTER_BUTTON;
    button.button_kind = EXPLORERKIT_FFI_BUTTON_PRIMARY;
    button.action = EXPLORERKIT_FFI_PRESSED;
    if (!dispatch_input(view, "button down", button)) {
      return false;
    }
    button.action = EXPLORERKIT_FFI_RELEASED;
    if (!dispatch_input(view, "button up", button)) {
      return false;
    }

    ExplorerKitFFIInput wheel = moved;
    wheel.kind = EXPLORERKIT_FFI_INPUT_POINTER_WHEEL;
    wheel.delta_x = 6.0;
    wheel.delta_y = 14.0;
    wheel.scroll_mode = EXPLORERKIT_FFI_SCROLL_PIXELS;
    if (!dispatch_input(view, "pixel wheel", wheel)) {
      return false;
    }

    ExplorerKitFFIInput focus{};
    focus.kind = EXPLORERKIT_FFI_INPUT_FOCUS;
    focus.is_focused = 1;
    if (!dispatch_input(view, "focus", focus)) {
      return false;
    }

    char text[] = "a";
    ExplorerKitFFIInput key{};
    key.kind = EXPLORERKIT_FFI_INPUT_KEYBOARD;
    key.action = EXPLORERKIT_FFI_PRESSED;
    key.key_kind = EXPLORERKIT_FFI_KEY_CHARACTER;
    key.text = text;
    if (!dispatch_input(view, "key", key)) {
      return false;
    }

    ExplorerKitFFIInput ime{};
    ime.kind = EXPLORERKIT_FFI_INPUT_IME_COMMIT;
    ime.text = text;
    if (!dispatch_input(view, "IME commit", ime)) {
      return false;
    }

    if (!expect_status("detach", explorerkit_ffi_view_detach(view),
                       EXPLORERKIT_FFI_OK)) {
      return false;
    }
  }
  if (!expect_retain_count("detach releases the parent", child, unretained)) {
    return false;
  }

  @autoreleasepool {
    for (int cycle = 0; cycle < 2; ++cycle) {
      if (!expect_status("reattach",
                         explorerkit_ffi_view_attach(view, parent, initial),
                         EXPLORERKIT_FFI_OK) ||
          !expect_status("recycle detach", explorerkit_ffi_view_detach(view),
                         EXPLORERKIT_FFI_OK)) {
        return false;
      }
    }
    if (!expect_status("attached reattach",
                       explorerkit_ffi_view_attach(view, parent, initial),
                       EXPLORERKIT_FFI_OK) ||
        !expect_retained("reattach retains the parent", child, unretained) ||
        !expect_status("destroy", explorerkit_ffi_runtime_destroy(runtime),
                       EXPLORERKIT_FFI_OK)) {
      return false;
    }
  }
  if (!expect_retain_count("runtime destroy releases the parent", child,
                           unretained) ||
      !expect_status("stale old view", explorerkit_ffi_view_detach(view),
                     EXPLORERKIT_FFI_STALE_HANDLE)) {
    return false;
  }

  ExplorerKitFFIRuntime replacement = 0;
  ExplorerKitFFIView replacement_view = 0;
  if (!create_runtime_and_view(&replacement, &replacement_view) ||
      replacement == runtime || replacement_view == view ||
      !dispatch_command(
          replacement_view, "second detached navigation",
          R"({"version":1,"command":"loadUrl","url":"data:text/html,%3Ctitle%3ESecond%3C/title%3Esecond-lifecycle"})") ||
      !expect_status("replacement attach",
                     explorerkit_ffi_view_attach(replacement_view, parent,
                                                 initial),
                     EXPLORERKIT_FFI_OK) ||
      !await_navigation(replacement, replacement_view, "second-lifecycle") ||
      !expect_status("replacement detach",
                     explorerkit_ffi_view_detach(replacement_view),
                     EXPLORERKIT_FFI_OK)) {
    return false;
  }

  return expect_status("replacement destroy",
                       explorerkit_ffi_runtime_destroy(replacement),
                       EXPLORERKIT_FFI_OK);
}

// Two views on one runtime, as the React Native adapter uses it: each gets its
// own events, and destroying one leaves the other working.
bool run_two_views(NSView *first_parent, NSView *second_parent) {
  current_case = "servo-two-views";
  ExplorerKitFFIRuntime runtime = 0;
  ExplorerKitFFIView first = 0;
  ExplorerKitFFIView second = 0;
  const ExplorerKitFFIViewport viewport{0, 0, 320, 240, 2.0F};
  std::string events;
  if (!create_runtime_and_view(&runtime, &first) ||
      !expect_status("create second view",
                     explorerkit_ffi_view_create(
                         runtime, EXPLORERKIT_FFI_ENGINE_SERVO, &second),
                     EXPLORERKIT_FFI_OK) ||
      !dispatch_command(
          first, "first view navigation",
          R"({"version":1,"command":"loadUrl","url":"data:text/html,two-views-first"})") ||
      !dispatch_command(
          second, "second view navigation",
          R"({"version":1,"command":"loadUrl","url":"data:text/html,two-views-second"})") ||
      !expect_status("first view attach",
                     explorerkit_ffi_view_attach(
                         first, (__bridge void *)first_parent, viewport),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("second view attach",
                     explorerkit_ffi_view_attach(
                         second, (__bridge void *)second_parent, viewport),
                     EXPLORERKIT_FFI_OK) ||
      !await_navigations(runtime,
                         {{first, "two-views-first"},
                          {second, "two-views-second"}},
                         &events)) {
    std::fprintf(stderr, "two views did not both navigate\n");
    return false;
  }
  if (reported_navigation(events, first, "two-views-second") ||
      reported_navigation(events, second, "two-views-first")) {
    std::fprintf(stderr, "a view reported the other view's navigation\n");
    return false;
  }

  if (!expect_status("first view detach", explorerkit_ffi_view_detach(first),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("first view destroy", explorerkit_ffi_view_destroy(first),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("destroyed view", explorerkit_ffi_view_detach(first),
                     EXPLORERKIT_FFI_STALE_HANDLE) ||
      !expect_status("second view resize",
                     explorerkit_ffi_view_update_viewport(
                         second, {0, 0, 300, 200, 2.0F}),
                     EXPLORERKIT_FFI_OK) ||
      !dispatch_command(
          second, "second view navigation after destroy",
          R"({"version":1,"command":"loadUrl","url":"data:text/html,two-views-after-destroy"})") ||
      !await_navigation(runtime, second, "two-views-after-destroy")) {
    std::fprintf(stderr, "the second view stopped working after the first was destroyed\n");
    return false;
  }

  return expect_status("second view detach",
                       explorerkit_ffi_view_detach(second),
                       EXPLORERKIT_FFI_OK) &&
         expect_status("two-view runtime destroy",
                       explorerkit_ffi_runtime_destroy(runtime),
                       EXPLORERKIT_FFI_OK);
}

#if EXPLORERKIT_TEST_SYSTEM_WEBVIEW

// Events not yet matched by await_event, across every runtime: view handles are
// unique, so a view's events never mix with another's.
NSMutableArray<NSDictionary *> *pending_events;

bool pump(ExplorerKitFFIRuntime runtime) {
  [[NSRunLoop currentRunLoop]
         runMode:NSDefaultRunLoopMode
      beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.01]];
  std::uint8_t *bytes = nullptr;
  std::size_t length = 0;
  if (!expect_status("update",
                     explorerkit_ffi_runtime_update(runtime, &bytes, &length),
                     EXPLORERKIT_FFI_OK)) {
    explorerkit_ffi_bytes_free(bytes, length);
    return false;
  }
  record_events(bytes, length);
  NSArray *events = [NSJSONSerialization
      JSONObjectWithData:[NSData dataWithBytes:bytes length:length]
                 options:0
                   error:nil];
  explorerkit_ffi_bytes_free(bytes, length);
  if (![events isKindOfClass:NSArray.class]) {
    std::fprintf(stderr, "update returned no JSON array\n");
    return false;
  }
  [pending_events addObjectsFromArray:events];
  return true;
}

// Updates the runtime until view reports an event that matches, and removes it.
NSDictionary *await_event(ExplorerKitFFIRuntime runtime,
                          ExplorerKitFFIView view, const char *what,
                          BOOL (^match)(NSString *name, NSDictionary *payload)) {
  NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:15];
  while (deadline.timeIntervalSinceNow > 0) {
    for (NSUInteger index = 0; index < pending_events.count; index++) {
      NSDictionary *tagged = pending_events[index];
      if ([tagged[@"view"] unsignedLongLongValue] == view &&
          match(tagged[@"event"][@"name"], tagged[@"event"][@"payload"])) {
        [pending_events removeObjectAtIndex:index];
        return tagged[@"event"][@"payload"];
      }
    }
    if (!pump(runtime)) {
      return nil;
    }
  }
  std::fprintf(stderr, "%s: timed out; events: %s\n", what,
               pending_events.description.UTF8String);
  return nil;
}

bool await_url(ExplorerKitFFIRuntime runtime, ExplorerKitFFIView view,
               NSString *url) {
  return await_event(runtime, view, url.UTF8String,
                     ^BOOL(NSString *name, NSDictionary *payload) {
                       return [name isEqualToString:@"urlChanged"] &&
                              [payload[@"url"] isEqual:url];
                     }) != nil;
}

bool await_title(ExplorerKitFFIRuntime runtime, ExplorerKitFFIView view,
                 NSString *title) {
  return await_event(runtime, view, title.UTF8String,
                     ^BOOL(NSString *name, NSDictionary *payload) {
                       return [name isEqualToString:@"pageTitleChanged"] &&
                              [payload[@"title"] isEqual:title];
                     }) != nil;
}

bool send(ExplorerKitFFIView view, const char *operation,
          NSDictionary *command) {
  NSMutableDictionary *envelope = [command mutableCopy];
  envelope[@"version"] = @1;
  NSData *json = [NSJSONSerialization dataWithJSONObject:envelope
                                                 options:0
                                                   error:nil];
  return expect_status(
      operation,
      explorerkit_ffi_view_dispatch_command(
          view, static_cast<const std::uint8_t *>(json.bytes), json.length),
      EXPLORERKIT_FFI_OK);
}

bool load(ExplorerKitFFIView view, NSString *url) {
  return send(view, url.UTF8String, @{@"command" : @"loadUrl", @"url" : url});
}

// Runs script from a timer, so the evaluation returns before a dialog blocks
// the page.
bool run_script(ExplorerKitFFIView view, NSString *script) {
  return send(view, script.UTF8String, @{
    @"command" : @"evaluateJavaScript",
    @"evaluationId" : [NSUUID UUID].UUIDString,
    @"script" : [NSString stringWithFormat:@"setTimeout(() => { %@ }), true",
                                           script]
  });
}

bool create_view(ExplorerKitFFIRuntime runtime, ExplorerKitFFIEngine engine,
                 ExplorerKitFFIView *view) {
  return expect_status("create view",
                       explorerkit_ffi_view_create(runtime, engine, view),
                       EXPLORERKIT_FFI_OK);
}

bool create_runtime(ExplorerKitFFIRuntime *runtime) {
  return expect_status("create runtime",
                       explorerkit_ffi_runtime_create(wake_callback, nullptr,
                                                      store_id.data(), runtime),
                       EXPLORERKIT_FFI_OK);
}

// One system view: page events, a navigation request and a dialog answered
// through commands, native input, and the attach cycle.
bool run_system_view(NSView *child) {
  current_case = "system-view";
  ExplorerKitFFIRuntime runtime = 0;
  ExplorerKitFFIView view = 0;
  NSString *first = @"data:text/html,%3Ctitle%3ESystem%3C/title%3Esystem-view";
  NSString *next = @"data:text/html,%3Ctitle%3ENext%3C/title%3Esystem-view-next";
  const ExplorerKitFFIViewport viewport{0, 0, 640, 480, 2.0F};
  if (!create_runtime(&runtime) ||
      !create_view(runtime, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW, &view) ||
      !expect_status("system attach",
                     explorerkit_ffi_view_attach(view, (__bridge void *)child,
                                                 viewport),
                     EXPLORERKIT_FFI_OK) ||
      !load(view, first) || !await_url(runtime, view, first) ||
      !await_title(runtime, view, @"System")) {
    std::fprintf(stderr, "the system view did not load its page\n");
    return false;
  }

  ExplorerKitFFIInput focus{};
  focus.kind = EXPLORERKIT_FFI_INPUT_FOCUS;
  focus.is_focused = 1;
  if (!expect_status("system input",
                     explorerkit_ffi_view_dispatch_input(view, focus),
                     EXPLORERKIT_FFI_UNSUPPORTED)) {
    return false;
  }

  if (!run_script(view, [NSString stringWithFormat:@"location.href = '%@'",
                                                   next])) {
    return false;
  }
  NSDictionary *request = await_event(
      runtime, view, "navigation request",
      ^BOOL(NSString *name, NSDictionary *payload) {
        return [name isEqualToString:@"navigationRequested"] &&
               [payload[@"url"] isEqual:next];
      });
  if (request == nil ||
      !send(view, "allow the navigation", @{
        @"command" : @"resolveNavigationRequest",
        @"navigationId" : request[@"navigationId"],
        @"allow" : @YES
      }) ||
      !await_url(runtime, view, next) ||
      await_event(runtime, view, "next page loaded",
                  ^BOOL(NSString *name, NSDictionary *payload) {
                    return [name isEqualToString:@"loadStatusChanged"] &&
                           [payload[@"status"] isEqual:@"Complete"];
                  }) == nil) {
    return false;
  }

  if (!run_script(view, @"alert('ExplorerKit'); document.title = 'Answered'")) {
    return false;
  }
  NSDictionary *dialog = await_event(
      runtime, view, "alert", ^BOOL(NSString *name, NSDictionary *payload) {
        return [name isEqualToString:@"simpleDialogRequested"] &&
               [payload[@"kind"] isEqual:@"alert"];
      });
  if (dialog == nil ||
      !send(view, "answer the alert", @{
        @"command" : @"resolveSimpleDialog",
        @"dialogId" : dialog[@"dialogId"],
        @"confirmed" : @YES
      }) ||
      !await_title(runtime, view, @"Answered")) {
    return false;
  }

  return expect_status("system detach", explorerkit_ffi_view_detach(view),
                       EXPLORERKIT_FFI_OK) &&
         expect_status("system reattach",
                       explorerkit_ffi_view_attach(
                           view, (__bridge void *)child, viewport),
                       EXPLORERKIT_FFI_OK) &&
         expect_status("system detach again",
                       explorerkit_ffi_view_detach(view), EXPLORERKIT_FFI_OK) &&
         expect_status("system destroy", explorerkit_ffi_view_destroy(view),
                       EXPLORERKIT_FFI_OK) &&
         expect_status("system view runtime destroy",
                       explorerkit_ffi_runtime_destroy(runtime),
                       EXPLORERKIT_FFI_OK);
}

// A system view on WebKit's default store, selected by a NULL store_id.
bool run_default_store_view(NSView *child) {
  current_case = "default-store-view";
  ExplorerKitFFIRuntime runtime = 0;
  ExplorerKitFFIView view = 0;
  NSString *page =
      @"data:text/html,%3Ctitle%3EDefault%3C/title%3Edefault-store-view";
  const ExplorerKitFFIViewport viewport{0, 0, 640, 480, 2.0F};
  return expect_status("create a default-store runtime",
                       explorerkit_ffi_runtime_create(wake_callback, nullptr,
                                                      nullptr, &runtime),
                       EXPLORERKIT_FFI_OK) &&
         create_view(runtime, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW, &view) &&
         expect_status("default-store attach",
                       explorerkit_ffi_view_attach(
                           view, (__bridge void *)child, viewport),
                       EXPLORERKIT_FFI_OK) &&
         load(view, page) && await_url(runtime, view, page) &&
         await_title(runtime, view, @"Default") &&
         expect_status("default-store detach",
                       explorerkit_ffi_view_detach(view), EXPLORERKIT_FFI_OK) &&
         expect_status("default-store destroy",
                       explorerkit_ffi_view_destroy(view), EXPLORERKIT_FFI_OK) &&
         expect_status("default-store runtime destroy",
                       explorerkit_ffi_runtime_destroy(runtime),
                       EXPLORERKIT_FFI_OK);
}

// A Servo view and a system view in one runtime, then a second runtime with a
// system view beside the runtime that owns Servo.
bool run_mixed_views(NSView *first_parent, NSView *second_parent) {
  current_case = "mixed-views";
  ExplorerKitFFIRuntime runtime = 0;
  ExplorerKitFFIView servo = 0;
  ExplorerKitFFIView system = 0;
  NSString *servo_url = @"data:text/html,mixed-servo";
  NSString *system_url = @"data:text/html,mixed-system";
  const ExplorerKitFFIViewport viewport{0, 0, 320, 240, 2.0F};
  if (!create_runtime(&runtime) ||
      !create_view(runtime, EXPLORERKIT_FFI_ENGINE_SERVO, &servo) ||
      !create_view(runtime, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW, &system) ||
      !load(servo, servo_url) || !load(system, system_url) ||
      !expect_status("mixed Servo attach",
                     explorerkit_ffi_view_attach(
                         servo, (__bridge void *)first_parent, viewport),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("mixed system attach",
                     explorerkit_ffi_view_attach(
                         system, (__bridge void *)second_parent, viewport),
                     EXPLORERKIT_FFI_OK) ||
      !await_url(runtime, servo, servo_url) ||
      !await_url(runtime, system, system_url) ||
      await_event(runtime, servo, "Servo navigation state",
                  ^BOOL(NSString *name, NSDictionary *) {
                    return [name isEqualToString:@"navigationStateChanged"];
                  }) == nil) {
    std::fprintf(stderr, "the mixed views did not both navigate\n");
    return false;
  }
  for (NSDictionary *tagged in pending_events) {
    const auto view = [tagged[@"view"] unsignedLongLongValue];
    NSString *url = tagged[@"event"][@"payload"][@"url"];
    if ((view == servo && [url isEqual:system_url]) ||
        (view == system && [url isEqual:servo_url])) {
      std::fprintf(stderr, "a view reported the other view's navigation\n");
      return false;
    }
  }

  current_case = "second-runtime";
  ExplorerKitFFIRuntime second = 0;
  ExplorerKitFFIView second_system = 0;
  ExplorerKitFFIView second_servo = 0;
  NSString *second_url = @"data:text/html,second-runtime-system";
  if (!create_runtime(&second) ||
      !create_view(second, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW,
                   &second_system) ||
      !create_view(second, EXPLORERKIT_FFI_ENGINE_SERVO, &second_servo) ||
      !expect_status("second runtime Servo attach",
                     explorerkit_ffi_view_attach(
                         second_servo, (__bridge void *)first_parent,
                         viewport),
                     EXPLORERKIT_FFI_RUNTIME_ERROR) ||
      !expect_status("second runtime system attach",
                     explorerkit_ffi_view_attach(
                         second_system, (__bridge void *)first_parent,
                         viewport),
                     EXPLORERKIT_FFI_OK) ||
      !load(second_system, second_url) ||
      !await_url(second, second_system, second_url) ||
      !expect_status("second runtime destroy",
                     explorerkit_ffi_runtime_destroy(second),
                     EXPLORERKIT_FFI_OK)) {
    std::fprintf(stderr, "a second runtime's system view failed beside the "
                         "runtime that owns Servo\n");
    return false;
  }

  current_case = "mixed-views";
  NSString *after = @"data:text/html,mixed-system-after";
  if (!expect_status("mixed Servo detach", explorerkit_ffi_view_detach(servo),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("mixed Servo destroy", explorerkit_ffi_view_destroy(servo),
                     EXPLORERKIT_FFI_OK) ||
      !load(system, after) || !await_url(runtime, system, after)) {
    std::fprintf(stderr, "the system view stopped working after the Servo "
                         "view was destroyed\n");
    return false;
  }
  return expect_status("mixed system detach",
                       explorerkit_ffi_view_detach(system),
                       EXPLORERKIT_FFI_OK) &&
         expect_status("mixed runtime destroy",
                       explorerkit_ffi_runtime_destroy(runtime),
                       EXPLORERKIT_FFI_OK);
}

#endif

} // namespace

int main(int argc, char **argv) {
  @autoreleasepool {
      [NSApplication sharedApplication];
      [NSApp setActivationPolicy:NSApplicationActivationPolicyAccessory];
      [NSApp finishLaunching];

      NSWindow *window = [[NSWindow alloc]
          initWithContentRect:NSMakeRect(0.0, 0.0, 400.0, 320.0)
                    styleMask:(NSWindowStyleMaskTitled |
                               NSWindowStyleMaskClosable)
                      backing:NSBackingStoreBuffered
                        defer:NO];
      NSView *parent =
          [[NSView alloc] initWithFrame:NSMakeRect(0.0, 0.0, 400.0, 320.0)];
      NSView *child = [[ExplorerKitLifecycleView alloc]
          initWithFrame:NSMakeRect(20.0, 30.0, 320.0, 240.0)];
      [child setWantsLayer:YES];
      [parent addSubview:child];
      NSView *sibling = [[ExplorerKitLifecycleView alloc]
          initWithFrame:NSMakeRect(40.0, 50.0, 320.0, 240.0)];
      [sibling setWantsLayer:YES];
      [parent addSubview:sibling];
      [window setContentView:parent];
      [window makeKeyAndOrderFront:nil];
      [NSApp activateIgnoringOtherApps:YES];
      [window displayIfNeeded];

      bool passed = run_lifecycle(child) && run_two_views(child, sibling);
#if EXPLORERKIT_TEST_SYSTEM_WEBVIEW
      pending_events = [NSMutableArray array];
      passed = passed && run_system_view(child) &&
               run_default_store_view(child) &&
               run_mixed_views(child, sibling);
#endif
      [sibling removeFromSuperview];
      [child removeFromSuperview];
      [window close];
      if (argc == 2) {
        if (FILE *result = std::fopen(argv[1], "w")) {
          std::fputs(passed ? "passed\n" : "failed\n", result);
          std::fclose(result);
        }
      }
      return passed ? EXIT_SUCCESS : EXIT_FAILURE;
    }
  }
