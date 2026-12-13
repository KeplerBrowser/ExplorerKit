#include "ExplorerKitFFI.h"

#include <array>
#include <atomic>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <string>
#include <thread>
#include <type_traits>
#include <vector>

namespace {

void wake_callback(void *context, ExplorerKitFFIRuntime runtime) noexcept {
  try {
    if (context == nullptr || runtime == 0) {
      std::terminate();
    }
    static_cast<std::atomic<unsigned> *>(context)->fetch_add(
        1, std::memory_order_relaxed);
  } catch (...) {
    std::terminate();
  }
}

static_assert(std::is_same_v<decltype(&wake_callback),
                             ExplorerKitFFIWakeCallback>);
static_assert(EXPLORERKIT_FFI_CONTRACT == 3);
static_assert(std::is_same_v<ExplorerKitFFIStatus, std::uint32_t>);
static_assert(std::is_same_v<ExplorerKitFFIEngine, std::uint32_t>);
static_assert(std::is_same_v<ExplorerKitFFIRuntime, std::uint64_t>);
static_assert(std::is_same_v<ExplorerKitFFIView, std::uint64_t>);
static_assert(EXPLORERKIT_FFI_MAX_COMMAND_BYTES == 1024U * 1024U);
static_assert(EXPLORERKIT_FFI_OK == 0 &&
              EXPLORERKIT_FFI_INVALID_ARGUMENT == 1 &&
              EXPLORERKIT_FFI_STALE_HANDLE == 2 &&
              EXPLORERKIT_FFI_WRONG_THREAD == 3 && EXPLORERKIT_FFI_BUSY == 4 &&
              EXPLORERKIT_FFI_UNSUPPORTED == 5 &&
              EXPLORERKIT_FFI_VIEW_FAILED == 6 &&
              EXPLORERKIT_FFI_RUNTIME_ERROR == 7 && EXPLORERKIT_FFI_PANIC == 8);
static_assert(EXPLORERKIT_FFI_ENGINE_SERVO == 1 &&
              EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW == 2);

static_assert(std::is_standard_layout_v<ExplorerKitFFIViewport>);
static_assert(sizeof(ExplorerKitFFIViewport) == 20);
static_assert(alignof(ExplorerKitFFIViewport) == 4);
static_assert(offsetof(ExplorerKitFFIViewport, x) == 0);
static_assert(offsetof(ExplorerKitFFIViewport, y) == 4);
static_assert(offsetof(ExplorerKitFFIViewport, width) == 8);
static_assert(offsetof(ExplorerKitFFIViewport, height) == 12);
static_assert(offsetof(ExplorerKitFFIViewport, scale_factor) == 16);

static_assert(std::is_standard_layout_v<ExplorerKitFFIInput>);
static_assert(sizeof(ExplorerKitFFIInput) == 72);
static_assert(alignof(ExplorerKitFFIInput) == 8);
static_assert(offsetof(ExplorerKitFFIInput, kind) == 0);
static_assert(offsetof(ExplorerKitFFIInput, x) == 4);
static_assert(offsetof(ExplorerKitFFIInput, y) == 8);
static_assert(offsetof(ExplorerKitFFIInput, delta_x) == 16);
static_assert(offsetof(ExplorerKitFFIInput, delta_y) == 24);
static_assert(offsetof(ExplorerKitFFIInput, button_kind) == 32);
static_assert(offsetof(ExplorerKitFFIInput, button_code) == 36);
static_assert(offsetof(ExplorerKitFFIInput, action) == 40);
static_assert(offsetof(ExplorerKitFFIInput, scroll_mode) == 44);
static_assert(offsetof(ExplorerKitFFIInput, key_kind) == 48);
static_assert(offsetof(ExplorerKitFFIInput, key_code) == 52);
static_assert(offsetof(ExplorerKitFFIInput, text) == 56);
static_assert(offsetof(ExplorerKitFFIInput, repeat) == 64);
static_assert(offsetof(ExplorerKitFFIInput, is_composing) == 65);
static_assert(offsetof(ExplorerKitFFIInput, is_focused) == 66);

constexpr std::array<std::uint8_t, 16> store_id{};

ExplorerKitFFIInput input(std::uint32_t kind) {
  ExplorerKitFFIInput value{};
  value.kind = kind;
  return value;
}

std::string last_error() {
  std::vector<char> buffer(explorerkit_ffi_copy_last_error(nullptr, 0) + 1,
                           'x');
  explorerkit_ffi_copy_last_error(buffer.data(), buffer.size());
  return std::string(buffer.data());
}

bool expect_status(const char *operation, ExplorerKitFFIStatus actual,
                   ExplorerKitFFIStatus expected) {
  if (actual == expected) {
    return true;
  }
  std::fprintf(stderr, "%s: expected status %u, got %u (%s)\n", operation,
               expected, actual, last_error().c_str());
  return false;
}

bool expect_true(const char *operation, bool condition) {
  if (condition) {
    return true;
  }
  std::fprintf(stderr, "%s: check failed\n", operation);
  return false;
}

ExplorerKitFFIStatus command(ExplorerKitFFIView view, const char *json) {
  return explorerkit_ffi_view_dispatch_command(
      view, reinterpret_cast<const std::uint8_t *>(json), std::strlen(json));
}

bool update_returns(ExplorerKitFFIRuntime runtime, const char *expected) {
  std::uint8_t *bytes = nullptr;
  std::size_t length = 1;
  if (!expect_status("update",
                     explorerkit_ffi_runtime_update(runtime, &bytes, &length),
                     EXPLORERKIT_FFI_OK)) {
    return false;
  }
  const std::string json(reinterpret_cast<const char *>(bytes), length);
  explorerkit_ffi_bytes_free(bytes, length);
  if (json != expected) {
    std::fprintf(stderr, "update: expected %s, got %s\n", expected,
                 json.c_str());
    return false;
  }
  return true;
}

} // namespace

int main() {
  std::atomic<unsigned> wakes{0};
  ExplorerKitFFIStatus status;

  status = explorerkit_ffi_runtime_create(wake_callback, &wakes,
                                          store_id.data(), nullptr);
  if (!expect_status("create rejects a null output", status,
                     EXPLORERKIT_FFI_INVALID_ARGUMENT) ||
      !expect_true("the failure is described", !last_error().empty())) {
    return EXIT_FAILURE;
  }

  ExplorerKitFFIRuntime runtime = 0;
  status = explorerkit_ffi_runtime_create(wake_callback, &wakes,
                                          store_id.data(), &runtime);
  if (!expect_status("create", status, EXPLORERKIT_FFI_OK) ||
      !expect_true("create returns a handle", runtime != 0)) {
    return EXIT_FAILURE;
  }

  ExplorerKitFFIView webkit = 1;
  status = explorerkit_ffi_view_create(
      runtime, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW, &webkit);
#if EXPLORERKIT_TEST_SYSTEM_WEBVIEW
  // This runtime's all-zero store_id is reserved by WebKit.
  if (!expect_status("a reserved store_id refuses system web views", status,
                     EXPLORERKIT_FFI_INVALID_ARGUMENT) ||
      !expect_true("a failed create writes no handle", webkit == 0) ||
      !expect_true("the reserved store_id is named",
                   last_error().find("store_id is reserved") !=
                       std::string::npos)) {
    return EXIT_FAILURE;
  }
  {
    constexpr std::array<std::uint8_t, 16> named{0x42, 0x42, 0x42, 0x42,
                                                 0x42, 0x42, 0x42, 0x42,
                                                 0x42, 0x42, 0x42, 0x42,
                                                 0x42, 0x42, 0x42, 0x42};
    ExplorerKitFFIRuntime other = 0;
    ExplorerKitFFIView system = 0;
    if (!expect_status("create a runtime with a named store",
                       explorerkit_ffi_runtime_create(nullptr, nullptr,
                                                      named.data(), &other),
                       EXPLORERKIT_FFI_OK) ||
        !expect_status("create a system web view",
                       explorerkit_ffi_view_create(
                           other, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW,
                           &system),
                       EXPLORERKIT_FFI_OK) ||
        !expect_status("destroy the system web view",
                       explorerkit_ffi_view_destroy(system),
                       EXPLORERKIT_FFI_OK) ||
        !expect_status("destroy the named-store runtime",
                       explorerkit_ffi_runtime_destroy(other),
                       EXPLORERKIT_FFI_OK)) {
      return EXIT_FAILURE;
    }
  }
  {
    // A NULL store_id selects WebKit's default store.
    ExplorerKitFFIRuntime other = 0;
    ExplorerKitFFIView system = 0;
    if (!expect_status("create a runtime on the default store",
                       explorerkit_ffi_runtime_create(nullptr, nullptr,
                                                      nullptr, &other),
                       EXPLORERKIT_FFI_OK) ||
        !expect_status("create a system web view on the default store",
                       explorerkit_ffi_view_create(
                           other, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW,
                           &system),
                       EXPLORERKIT_FFI_OK) ||
        !expect_status("destroy the default-store view",
                       explorerkit_ffi_view_destroy(system),
                       EXPLORERKIT_FFI_OK) ||
        !expect_status("destroy the default-store runtime",
                       explorerkit_ffi_runtime_destroy(other),
                       EXPLORERKIT_FFI_OK)) {
      return EXIT_FAILURE;
    }
  }
#else
  if (!expect_status("system web views are unsupported here", status,
                     EXPLORERKIT_FFI_UNSUPPORTED) ||
      !expect_true("a failed create writes no handle", webkit == 0)) {
    return EXIT_FAILURE;
  }
#endif
  status = explorerkit_ffi_view_create(runtime, 0, &webkit);
  if (!expect_status("there is no default engine", status,
                     EXPLORERKIT_FFI_INVALID_ARGUMENT)) {
    return EXIT_FAILURE;
  }

  ExplorerKitFFIView view = 0;
  status = explorerkit_ffi_view_create(runtime, EXPLORERKIT_FFI_ENGINE_SERVO,
                                       &view);
  if (!expect_status("create a Servo view", status, EXPLORERKIT_FFI_OK) ||
      !expect_true("views and runtimes share one counter",
                   view != 0 && view != runtime)) {
    return EXIT_FAILURE;
  }

  if (!expect_status("a runtime handle is not a view",
                     explorerkit_ffi_view_detach(runtime),
                     EXPLORERKIT_FFI_STALE_HANDLE) ||
      !expect_status("a view handle is not a runtime",
                     explorerkit_ffi_runtime_destroy(view),
                     EXPLORERKIT_FFI_STALE_HANDLE) ||
      !expect_status("0 is no handle", explorerkit_ffi_view_detach(0),
                     EXPLORERKIT_FFI_STALE_HANDLE)) {
    return EXIT_FAILURE;
  }

  ExplorerKitFFIStatus off_main = EXPLORERKIT_FFI_OK;
  std::thread([&] { off_main = explorerkit_ffi_view_detach(view); }).join();
  if (!expect_status("calls off the main thread are refused", off_main,
                     EXPLORERKIT_FFI_WRONG_THREAD)) {
    return EXIT_FAILURE;
  }

  const ExplorerKitFFIViewport viewport{0, 0, 320, 240, 2.0F};
  status = explorerkit_ffi_view_attach(view, nullptr, viewport);
  if (!expect_status("attach rejects a null parent", status,
                     EXPLORERKIT_FFI_INVALID_ARGUMENT)) {
    return EXIT_FAILURE;
  }

  constexpr char reload_json[] = "{\"version\":1,\"command\":\"reload\"}";
  std::array<std::uint8_t, sizeof(reload_json) - 1> reload_command{};
  std::memcpy(reload_command.data(), reload_json, reload_command.size());

  status = explorerkit_ffi_view_dispatch_command(view, nullptr, 1);
  if (!expect_status("command dispatch rejects a null pointer", status,
                     EXPLORERKIT_FFI_INVALID_ARGUMENT)) {
    return EXIT_FAILURE;
  }
  status =
      explorerkit_ffi_view_dispatch_command(view, reload_command.data(), 0);
  if (!expect_status("command dispatch rejects zero bytes", status,
                     EXPLORERKIT_FFI_INVALID_ARGUMENT)) {
    return EXIT_FAILURE;
  }

  std::vector<std::uint8_t> oversized_command(
      EXPLORERKIT_FFI_MAX_COMMAND_BYTES + 1, ' ');
  std::memcpy(oversized_command.data(), reload_json, reload_command.size());
  status = explorerkit_ffi_view_dispatch_command(
      view, oversized_command.data(), oversized_command.size());
  if (!expect_status("command dispatch rejects oversized input", status,
                     EXPLORERKIT_FFI_INVALID_ARGUMENT)) {
    return EXIT_FAILURE;
  }

  constexpr std::uint8_t invalid_utf8[]{0xFF};
  status = explorerkit_ffi_view_dispatch_command(view, invalid_utf8,
                                                 sizeof(invalid_utf8));
  if (!expect_status("command dispatch rejects invalid UTF-8", status,
                     EXPLORERKIT_FFI_INVALID_ARGUMENT) ||
      !expect_status("Rust rejects invalid command JSON", command(view, "{"),
                     EXPLORERKIT_FFI_INVALID_ARGUMENT) ||
      !expect_status("Rust rejects an invalid envelope",
                     command(view, "{\"version\":2,\"command\":\"reload\"}"),
                     EXPLORERKIT_FFI_INVALID_ARGUMENT)) {
    return EXIT_FAILURE;
  }

  status = explorerkit_ffi_view_dispatch_command(view, reload_command.data(),
                                                 reload_command.size());
  if (!expect_status("command dispatch accepts an exact non-NUL slice", status,
                     EXPLORERKIT_FFI_OK)) {
    return EXIT_FAILURE;
  }

  constexpr char command_with_trailing_bytes[] =
      "{\"version\":1,\"command\":\"reload\"}not part of the command";
  status = explorerkit_ffi_view_dispatch_command(
      view,
      reinterpret_cast<const std::uint8_t *>(command_with_trailing_bytes),
      reload_command.size());
  if (!expect_status("command dispatch excludes bytes after the length",
                     status, EXPLORERKIT_FFI_OK)) {
    return EXIT_FAILURE;
  }

  if (!expect_status(
          "unsupported Stop is a runtime error",
          command(view, "{\"version\":1,\"command\":\"stopLoading\"}"),
          EXPLORERKIT_FFI_RUNTIME_ERROR) ||
      !expect_status(
          "queue a detached load",
          command(view, "{\"version\":1,\"command\":\"loadUrl\","
                        "\"url\":\"example.com\"}"),
          EXPLORERKIT_FFI_OK) ||
      !expect_status("a detached viewport update is a runtime error",
                     explorerkit_ffi_view_update_viewport(view, viewport),
                     EXPLORERKIT_FFI_RUNTIME_ERROR) ||
      !expect_status(
          "queue detached JavaScript",
          command(view, "{\"version\":1,\"command\":\"evaluateJavaScript\","
                        "\"evaluationId\":\"detached\",\"script\":\"1 + 1\"}"),
          EXPLORERKIT_FFI_OK) ||
      !expect_status(
          "dispatch accepts a navigation answer",
          command(view,
                  "{\"version\":1,\"command\":\"resolveNavigationRequest\","
                  "\"navigationId\":\"navigation-1\",\"allow\":true}"),
          EXPLORERKIT_FFI_OK)) {
    return EXIT_FAILURE;
  }

  auto pointer = input(EXPLORERKIT_FFI_INPUT_POINTER_BUTTON);
  pointer.button_kind = EXPLORERKIT_FFI_BUTTON_OTHER;
  pointer.button_code = UINT16_MAX;
  pointer.action = EXPLORERKIT_FFI_PRESSED;
  auto keyboard = input(EXPLORERKIT_FFI_INPUT_KEYBOARD);
  keyboard.key_kind = EXPLORERKIT_FFI_KEY_CHARACTER;
  keyboard.text = "Enter";
  keyboard.action = EXPLORERKIT_FFI_PRESSED;
  auto invalid_key = keyboard;
  invalid_key.key_code = 1;
  if (!expect_status("accept detached pointer input",
                     explorerkit_ffi_view_dispatch_input(view, pointer),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("accept detached keyboard input",
                     explorerkit_ffi_view_dispatch_input(view, keyboard),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("reject a character key with a code",
                     explorerkit_ffi_view_dispatch_input(view, invalid_key),
                     EXPLORERKIT_FFI_INVALID_ARGUMENT)) {
    return EXIT_FAILURE;
  }

  if (!expect_status("first detached detach",
                     explorerkit_ffi_view_detach(view), EXPLORERKIT_FFI_OK) ||
      !expect_status("second detached detach",
                     explorerkit_ffi_view_detach(view), EXPLORERKIT_FFI_OK) ||
      !update_returns(runtime, "[]")) {
    return EXIT_FAILURE;
  }

  std::uint8_t *bytes = nullptr;
  status = explorerkit_ffi_runtime_update(runtime, &bytes, nullptr);
  if (!expect_status("update rejects a null length", status,
                     EXPLORERKIT_FFI_INVALID_ARGUMENT)) {
    return EXIT_FAILURE;
  }
  explorerkit_ffi_bytes_free(nullptr, 0);

  ExplorerKitFFIView sibling = 0;
  if (!expect_status("create a sibling view",
                     explorerkit_ffi_view_create(
                         runtime, EXPLORERKIT_FFI_ENGINE_SERVO, &sibling),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("destroy a view", explorerkit_ffi_view_destroy(view),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("a destroyed view is stale",
                     explorerkit_ffi_view_detach(view),
                     EXPLORERKIT_FFI_STALE_HANDLE) ||
      !expect_status("its sibling still works",
                     explorerkit_ffi_view_dispatch_command(
                         sibling, reload_command.data(),
                         reload_command.size()),
                     EXPLORERKIT_FFI_OK) ||
      !update_returns(runtime, "[]")) {
    return EXIT_FAILURE;
  }

  if (!expect_status("destroy", explorerkit_ffi_runtime_destroy(runtime),
                     EXPLORERKIT_FFI_OK) ||
      !expect_status("destroy makes the runtime stale",
                     explorerkit_ffi_runtime_destroy(runtime),
                     EXPLORERKIT_FFI_STALE_HANDLE) ||
      !expect_status("destroy makes its views stale",
                     explorerkit_ffi_view_detach(sibling),
                     EXPLORERKIT_FFI_STALE_HANDLE)) {
    return EXIT_FAILURE;
  }

  char truncated[4] = {'x', 'x', 'x', 'x'};
  const std::size_t length =
      explorerkit_ffi_copy_last_error(truncated, sizeof(truncated));
  if (!expect_true("the last error is truncated and terminated",
                   length > 3 && truncated[3] == '\0')) {
    return EXIT_FAILURE;
  }
  return EXIT_SUCCESS;
}
