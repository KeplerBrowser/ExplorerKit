#ifndef EXPLORERKIT_CONTROLLER_H
#define EXPLORERKIT_CONTROLLER_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum {
  EXPLORERKIT_CONTROLLER_OK = 0,
  EXPLORERKIT_CONTROLLER_INVALID_ARGUMENT = 1,
  EXPLORERKIT_CONTROLLER_STALE_HANDLE = 2,
  EXPLORERKIT_CONTROLLER_BUSY = 3,
  EXPLORERKIT_CONTROLLER_INTERNAL_ERROR = 4,
  EXPLORERKIT_CONTROLLER_PANIC = 5,
};

typedef struct {
  uint32_t status;
  uint64_t handle;
  const uint8_t *bytes;
  size_t len;
} ExplorerKitControllerResult;

// Calls for one handle are synchronous and must be serialized. The iOS adapter calls these on
// its main thread; the ABI itself does not claim or enforce a UI thread.
ExplorerKitControllerResult explorerkit_controller_create(void);
ExplorerKitControllerResult explorerkit_controller_dispatch(
    uint64_t handle, const uint8_t *bytes, size_t len);
ExplorerKitControllerResult explorerkit_controller_destroy(uint64_t handle);

// Result bytes are exact-length, read-only, and not NUL-terminated. Copy them before freeing.
// Call exactly once for every returned result. Null/zero empty results are accepted, and free is
// thread-agnostic. Mutation, double-free, and access after free are invalid caller behavior.
void explorerkit_controller_result_free(ExplorerKitControllerResult result);

#ifdef __cplusplus
}
#endif

#endif
