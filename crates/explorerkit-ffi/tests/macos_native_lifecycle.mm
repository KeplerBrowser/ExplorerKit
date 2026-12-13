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

static_assert(EXPLORERKIT_FFI_CONTRACT == 1);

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

constexpr std::array<std::uint8_t, 16> store_id{};

bool expect_status(const char *operation, ExplorerKitFFIStatus actual,
                   ExplorerKitFFIStatus expected) {
  if (actual == expected) {
    return true;
  }
  std::fprintf(stderr, "%s: expected status %u, got %u\n", operation, expected,
               actual);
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

      const bool passed =
          run_lifecycle(child) && run_two_views(child, sibling);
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
