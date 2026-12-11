#pragma once

#import <Foundation/Foundation.h>
#import <ExplorerKitFFI/ExplorerKitFFI.h>

// Destroys a runtime or view handle, retrying on the main queue while the
// boundary answers WRONG_THREAD or BUSY. Both handle kinds are uint64_t.
typedef ExplorerKitFFIStatus (*ExplorerKitDestroyHandleFunction)(uint64_t handle);

@interface ExplorerKitHandleDestroyOwner : NSObject
- (instancetype)initWithHandle:(uint64_t)handle
              callbackLifetime:(id)callbackLifetime
                nativeLifetime:(id)nativeLifetime
                       destroy:(ExplorerKitDestroyHandleFunction)destroy;
- (void)destroyHandle;
@end

@implementation ExplorerKitHandleDestroyOwner {
  uint64_t _handle;
  id _callbackLifetime;
  id _nativeLifetime;
  ExplorerKitDestroyHandleFunction _destroy;
}

- (instancetype)initWithHandle:(uint64_t)handle
              callbackLifetime:(id)callbackLifetime
                nativeLifetime:(id)nativeLifetime
                       destroy:(ExplorerKitDestroyHandleFunction)destroy
{
  if ((self = [super init])) {
    _handle = handle;
    _callbackLifetime = callbackLifetime;
    _nativeLifetime = nativeLifetime;
    _destroy = destroy;
  }
  return self;
}

- (void)destroyHandle
{
  if (_handle == 0) {
    return;
  }

  ExplorerKitFFIStatus status = _destroy(_handle);
  if (status == EXPLORERKIT_FFI_WRONG_THREAD || status == EXPLORERKIT_FFI_BUSY) {
    dispatch_async(dispatch_get_main_queue(), ^{
      [self destroyHandle];
    });
    return;
  }

  // STALE_HANDLE means the handle is already gone, for example after a panic
  // retired its runtime; PANIC still retires it. Either way the boundary no
  // longer uses the lifetimes.
  _handle = 0;
  _callbackLifetime = nil;
  _nativeLifetime = nil;
}

@end

static inline BOOL ExplorerKitDestroyHandle(
    uint64_t *handle,
    id callbackLifetime,
    id nativeLifetime,
    ExplorerKitDestroyHandleFunction destroy)
{
  if (handle == nullptr || *handle == 0) {
    return NO;
  }

  ExplorerKitHandleDestroyOwner *owner =
      [[ExplorerKitHandleDestroyOwner alloc] initWithHandle:*handle
                                           callbackLifetime:callbackLifetime
                                             nativeLifetime:nativeLifetime
                                                    destroy:destroy];
  *handle = 0;
  [owner destroyHandle];
  return YES;
}
