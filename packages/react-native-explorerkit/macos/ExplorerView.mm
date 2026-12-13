#include <algorithm>
#include <cmath>
#include <cstdint>
#include <cstring>
#include <limits>
#include <memory>
#include <string>
#include <vector>

#import <AppKit/AppKit.h>
#import <React/RCTViewComponentView.h>
#import <react/renderer/components/ExplorerViewSpec/ComponentDescriptors.h>
#import <react/renderer/components/ExplorerViewSpec/EventEmitters.h>
#import <react/renderer/components/ExplorerViewSpec/Props.h>
#import <react/renderer/components/ExplorerViewSpec/RCTComponentViewHelpers.h>

#import <ExplorerKitFFI/ExplorerKitFFI.h>

#import "ExplorerKitHandleDestroy.h"

// Written against contract 3. A framework built with system-webview can also
// host system web views; this adapter creates only Servo views, so its
// runtime's all-zero store id, which WebKit reserves, never reaches WebKit.
static_assert(EXPLORERKIT_FFI_CONTRACT == 3, "ExplorerView.mm targets ExplorerKitFFI contract 3");

using namespace facebook::react;

@class ExplorerView;
@class ExplorerKitSharedRuntime;

@interface ExplorerKitWakeContext : NSObject
@property (atomic, weak) ExplorerKitSharedRuntime *runtime;
@end

// One ExplorerKitFFI runtime for the process: only one runtime may own Servo,
// so every ExplorerView is a view handle on this runtime. It is created for
// the first view and destroyed when the last view is released.
@interface ExplorerKitSharedRuntime : NSObject
+ (instancetype)shared;
- (ExplorerKitFFIView)createViewFor:(ExplorerView *)view;
- (void)releaseView:(ExplorerKitFFIView)handle nativeLifetime:(id)nativeLifetime;
- (void)pumpRuntime:(ExplorerKitFFIRuntime)runtime;
- (void)pump;
- (void)retire;
@end

@interface ExplorerKitContentView : NSView <NSTextInputClient>
@property (nonatomic, weak) ExplorerView *explorerView;
- (void)resetTextInput;
@end

@interface ExplorerView : RCTViewComponentView <RCTExplorerViewViewProtocol>
- (void)installAdapterLifetimes;
- (void)syncSurface;
- (void)loadURLIfNeeded;
- (void)loadURLIfNeededAllowingDetached:(BOOL)allowDetached;
- (ExplorerKitFFIStatus)dispatchControllerCommand:(NSString *)commandJson;
- (void)dispatchInput:(ExplorerKitFFIInput)input;
- (void)receiveTaggedEvent:(NSDictionary<NSString *, id> *)event;
- (void)runtimeRetired;
- (void)receiveEvent:(NSDictionary<NSString *, id> *)event;
@end

@implementation ExplorerKitWakeContext
@end

static std::string ExplorerKitStdString(id value)
{
  if (![value isKindOfClass:NSString.class]) {
    return {};
  }
  return std::string([(NSString *)value UTF8String] ?: "");
}

static NSDictionary<NSString *, id> *ExplorerKitDictionary(id value)
{
  return [value isKindOfClass:NSDictionary.class] ? value : nil;
}

static NSArray *ExplorerKitArray(id value)
{
  return [value isKindOfClass:NSArray.class] ? value : nil;
}

static NSString *ExplorerKitString(id value)
{
  return [value isKindOfClass:NSString.class] ? value : nil;
}

static BOOL ExplorerKitBool(id value)
{
  return [value isKindOfClass:NSNumber.class] && [(NSNumber *)value boolValue];
}

static int ExplorerKitInt(id value)
{
  if (![value isKindOfClass:NSNumber.class]) {
    return 0;
  }
  NSInteger integer = [(NSNumber *)value integerValue];
  return static_cast<int>(std::clamp<NSInteger>(
      integer, std::numeric_limits<int>::min(), std::numeric_limits<int>::max()));
}

static void ExplorerKitWake(void *context, ExplorerKitFFIRuntime runtime) noexcept
{
  try {
    @try {
      ExplorerKitWakeContext *wakeContext = (__bridge ExplorerKitWakeContext *)context;
      dispatch_async(dispatch_get_main_queue(), ^{
        [wakeContext.runtime pumpRuntime:runtime];
      });
    } @catch (__unused NSException *exception) {
    }
  } catch (...) {
  }
}

static BOOL ExplorerKitNamedKey(NSEvent *event, uint32_t *keyCode)
{
  NSString *characters = event.charactersIgnoringModifiers;
  if (characters.length == 0) {
    return NO;
  }

  switch ([characters characterAtIndex:0]) {
    case NSBackspaceCharacter:
      *keyCode = EXPLORERKIT_FFI_KEY_BACKSPACE;
      return YES;
    case NSDeleteCharacter:
    case NSDeleteFunctionKey:
      *keyCode = EXPLORERKIT_FFI_KEY_DELETE;
      return YES;
    case NSEnterCharacter:
    case NSCarriageReturnCharacter:
      *keyCode = EXPLORERKIT_FFI_KEY_ENTER;
      return YES;
    case NSTabCharacter:
      *keyCode = EXPLORERKIT_FFI_KEY_TAB;
      return YES;
    case 0x1b:
      *keyCode = EXPLORERKIT_FFI_KEY_ESCAPE;
      return YES;
    case ' ':
      *keyCode = EXPLORERKIT_FFI_KEY_SPACE;
      return YES;
    case NSLeftArrowFunctionKey:
      *keyCode = EXPLORERKIT_FFI_KEY_ARROW_LEFT;
      return YES;
    case NSRightArrowFunctionKey:
      *keyCode = EXPLORERKIT_FFI_KEY_ARROW_RIGHT;
      return YES;
    case NSUpArrowFunctionKey:
      *keyCode = EXPLORERKIT_FFI_KEY_ARROW_UP;
      return YES;
    case NSDownArrowFunctionKey:
      *keyCode = EXPLORERKIT_FFI_KEY_ARROW_DOWN;
      return YES;
    default:
      return NO;
  }
}

@implementation ExplorerKitContentView {
  NSMutableAttributedString *_markedText;
  NSString *_interpretedText;
  NSRange _selectedRange;
  NSTrackingArea *_trackingArea;
  BOOL _compositionActive;
  BOOL _interpretedTextWasComposing;
  BOOL _interpretingKeyEvent;
}

- (instancetype)initWithFrame:(NSRect)frame
{
  if ((self = [super initWithFrame:frame])) {
    _markedText = [[NSMutableAttributedString alloc] init];
    _selectedRange = NSMakeRange(0, 0);
    self.wantsLayer = YES;
  }
  return self;
}

- (BOOL)isFlipped
{
  return YES;
}

- (BOOL)acceptsFirstResponder
{
  return YES;
}

- (BOOL)acceptsFirstMouse:(NSEvent *)event
{
  return YES;
}

- (void)viewDidMoveToWindow
{
  [super viewDidMoveToWindow];
  [self updateTrackingAreas];
  [self.explorerView syncSurface];
}

- (void)viewDidChangeBackingProperties
{
  [super viewDidChangeBackingProperties];
  [self.explorerView syncSurface];
}

- (void)updateTrackingAreas
{
  [super updateTrackingAreas];
  if (_trackingArea != nil) {
    [self removeTrackingArea:_trackingArea];
  }
  NSTrackingAreaOptions options =
      NSTrackingMouseEnteredAndExited | NSTrackingMouseMoved | NSTrackingActiveInKeyWindow |
      NSTrackingInVisibleRect;
  _trackingArea = [[NSTrackingArea alloc] initWithRect:NSZeroRect
                                               options:options
                                                 owner:self
                                              userInfo:nil];
  [self addTrackingArea:_trackingArea];
}

- (CGFloat)backingScale
{
  return self.window.backingScaleFactor ?: NSScreen.mainScreen.backingScaleFactor ?: 1.0;
}

- (NSPoint)physicalPointForEvent:(NSEvent *)event
{
  NSPoint point = [self convertPoint:event.locationInWindow fromView:nil];
  CGFloat scale = self.backingScale;
  return NSMakePoint(point.x * scale, point.y * scale);
}

- (void)dispatchPointerEvent:(NSEvent *)event kind:(uint32_t)kind action:(uint32_t)action
{
  NSPoint point = [self physicalPointForEvent:event];
  ExplorerKitFFIInput input = {};
  input.kind = kind;
  input.x = point.x;
  input.y = point.y;
  input.action = action;

  NSInteger button = event.buttonNumber;
  if (button == 0) {
    input.button_kind = EXPLORERKIT_FFI_BUTTON_PRIMARY;
  } else if (button == 1) {
    input.button_kind = EXPLORERKIT_FFI_BUTTON_SECONDARY;
  } else if (button == 2) {
    input.button_kind = EXPLORERKIT_FFI_BUTTON_MIDDLE;
  } else if (button == 3) {
    input.button_kind = EXPLORERKIT_FFI_BUTTON_BACK;
  } else if (button == 4) {
    input.button_kind = EXPLORERKIT_FFI_BUTTON_FORWARD;
  } else {
    input.button_kind = EXPLORERKIT_FFI_BUTTON_OTHER;
    input.button_code = static_cast<uint32_t>(
        std::clamp<NSInteger>(button, 0, std::numeric_limits<uint16_t>::max()));
  }

  [self.explorerView dispatchInput:input];
}

- (void)mouseMoved:(NSEvent *)event
{
  [self dispatchPointerEvent:event
                        kind:EXPLORERKIT_FFI_INPUT_POINTER_MOVE
                      action:EXPLORERKIT_FFI_RELEASED];
}

- (void)mouseDragged:(NSEvent *)event
{
  [self mouseMoved:event];
}

- (void)rightMouseDragged:(NSEvent *)event
{
  [self mouseMoved:event];
}

- (void)otherMouseDragged:(NSEvent *)event
{
  [self mouseMoved:event];
}

- (void)mouseExited:(NSEvent *)event
{
  ExplorerKitFFIInput input = {};
  input.kind = EXPLORERKIT_FFI_INPUT_POINTER_LEAVE;
  [self.explorerView dispatchInput:input];
}

- (void)mouseDown:(NSEvent *)event
{
  [self.window makeFirstResponder:self];
  [self dispatchPointerEvent:event
                        kind:EXPLORERKIT_FFI_INPUT_POINTER_BUTTON
                      action:EXPLORERKIT_FFI_PRESSED];
}

- (void)mouseUp:(NSEvent *)event
{
  [self dispatchPointerEvent:event
                        kind:EXPLORERKIT_FFI_INPUT_POINTER_BUTTON
                      action:EXPLORERKIT_FFI_RELEASED];
}

- (void)rightMouseDown:(NSEvent *)event
{
  [self mouseDown:event];
}

- (void)rightMouseUp:(NSEvent *)event
{
  [self mouseUp:event];
}

- (void)otherMouseDown:(NSEvent *)event
{
  [self mouseDown:event];
}

- (void)otherMouseUp:(NSEvent *)event
{
  [self mouseUp:event];
}

- (void)scrollWheel:(NSEvent *)event
{
  NSPoint point = [self physicalPointForEvent:event];
  CGFloat scale = self.backingScale;
  ExplorerKitFFIInput input = {};
  input.kind = EXPLORERKIT_FFI_INPUT_POINTER_WHEEL;
  input.x = point.x;
  input.y = point.y;
  input.scroll_mode = event.hasPreciseScrollingDeltas
      ? EXPLORERKIT_FFI_SCROLL_PIXELS
      : EXPLORERKIT_FFI_SCROLL_LINES;
  input.delta_x = event.scrollingDeltaX * (event.hasPreciseScrollingDeltas ? scale : 1.0);
  input.delta_y = event.scrollingDeltaY * (event.hasPreciseScrollingDeltas ? scale : 1.0);
  [self.explorerView dispatchInput:input];
}

- (void)dispatchKeyboardEvent:(NSEvent *)event
                       action:(uint32_t)action
                characterText:(NSString *)characterText
{
  ExplorerKitFFIInput input = {};
  input.kind = EXPLORERKIT_FFI_INPUT_KEYBOARD;
  input.action = action;
  input.repeat = event.isARepeat;
  input.is_composing = self.hasMarkedText;

  uint32_t keyCode = 0;
  if (ExplorerKitNamedKey(event, &keyCode)) {
    input.key_kind = EXPLORERKIT_FFI_KEY_NAMED;
    input.key_code = keyCode;
    [self.explorerView dispatchInput:input];
    return;
  }

  NSString *characters = characterText ?: event.charactersIgnoringModifiers;
  if (characters.length == 0) {
    return;
  }
  input.key_kind = EXPLORERKIT_FFI_KEY_CHARACTER;
  input.text = characters.UTF8String;
  [self.explorerView dispatchInput:input];
}

- (void)keyDown:(NSEvent *)event
{
  uint32_t keyCode = 0;
  if (ExplorerKitNamedKey(event, &keyCode)) {
    [self dispatchKeyboardEvent:event
                         action:EXPLORERKIT_FFI_PRESSED
                  characterText:nil];
    [self interpretKeyEvents:@[ event ]];
    return;
  }

  _interpretedText = nil;
  _interpretedTextWasComposing = NO;
  _interpretingKeyEvent = YES;
  [self interpretKeyEvents:@[ event ]];
  _interpretingKeyEvent = NO;

  if (_interpretedText.length > 0) {
    if (_interpretedTextWasComposing) {
      ExplorerKitFFIInput input = {};
      input.kind = EXPLORERKIT_FFI_INPUT_IME_COMMIT;
      input.text = _interpretedText.UTF8String;
      [self.explorerView dispatchInput:input];
    } else {
      [self dispatchKeyboardEvent:event
                           action:EXPLORERKIT_FFI_PRESSED
                    characterText:_interpretedText];
    }
  } else if (!_compositionActive) {
    [self dispatchKeyboardEvent:event
                         action:EXPLORERKIT_FFI_PRESSED
                  characterText:nil];
  }
  _interpretedText = nil;
}

- (void)keyUp:(NSEvent *)event
{
  [self dispatchKeyboardEvent:event
                       action:EXPLORERKIT_FFI_RELEASED
                characterText:nil];
}

- (BOOL)becomeFirstResponder
{
  BOOL accepted = [super becomeFirstResponder];
  if (accepted) {
    ExplorerKitFFIInput input = {};
    input.kind = EXPLORERKIT_FFI_INPUT_FOCUS;
    input.is_focused = 1;
    [self.explorerView dispatchInput:input];
  }
  return accepted;
}

- (BOOL)resignFirstResponder
{
  BOOL accepted = [super resignFirstResponder];
  if (accepted) {
    ExplorerKitFFIInput input = {};
    input.kind = EXPLORERKIT_FFI_INPUT_FOCUS;
    input.is_focused = 0;
    [self.explorerView dispatchInput:input];
  }
  return accepted;
}

- (void)insertText:(id)string replacementRange:(NSRange)replacementRange
{
  NSString *text = [string isKindOfClass:NSAttributedString.class]
      ? [(NSAttributedString *)string string]
      : ExplorerKitString(string);
  if (text.length > 0) {
    BOOL wasComposing = _compositionActive || self.hasMarkedText;
    if (_interpretingKeyEvent) {
      _interpretedText = [text copy];
      _interpretedTextWasComposing = wasComposing;
    } else {
      ExplorerKitFFIInput input = {};
      input.kind = EXPLORERKIT_FFI_INPUT_IME_COMMIT;
      input.text = text.UTF8String;
      [self.explorerView dispatchInput:input];
    }
  }
  [self resetTextInput];
}

- (void)setMarkedText:(id)string
        selectedRange:(NSRange)selectedRange
      replacementRange:(NSRange)replacementRange
{
  NSAttributedString *value = [string isKindOfClass:NSAttributedString.class]
      ? string
      : [[NSAttributedString alloc] initWithString:ExplorerKitString(string) ?: @""];
  [_markedText setAttributedString:value];
  _selectedRange = selectedRange;
  _compositionActive = YES;
}

- (void)unmarkText
{
  [self resetTextInput];
}

- (void)resetTextInput
{
  [_markedText setAttributedString:[[NSAttributedString alloc] initWithString:@""]];
  _selectedRange = NSMakeRange(0, 0);
  _compositionActive = NO;
}

- (NSRange)selectedRange
{
  return _selectedRange;
}

- (NSRange)markedRange
{
  return _markedText.length > 0 ? NSMakeRange(0, _markedText.length) : NSMakeRange(NSNotFound, 0);
}

- (BOOL)hasMarkedText
{
  return _markedText.length > 0;
}

- (NSArray<NSAttributedStringKey> *)validAttributesForMarkedText
{
  return @[];
}

- (NSAttributedString *)attributedSubstringForProposedRange:(NSRange)range
                                               actualRange:(NSRangePointer)actualRange
{
  if (actualRange != nullptr) {
    *actualRange = NSMakeRange(NSNotFound, 0);
  }
  return nil;
}

- (NSUInteger)characterIndexForPoint:(NSPoint)point
{
  return 0;
}

- (NSRect)firstRectForCharacterRange:(NSRange)range actualRange:(NSRangePointer)actualRange
{
  if (actualRange != nullptr) {
    *actualRange = range;
  }
  NSRect rect = [self convertRect:self.bounds toView:nil];
  return self.window != nil ? [self.window convertRectToScreen:rect] : rect;
}

- (void)doCommandBySelector:(SEL)selector
{
}

@end

@implementation ExplorerKitSharedRuntime {
  ExplorerKitWakeContext *_wakeContext;
  ExplorerKitFFIRuntime _runtime;
  NSMapTable<NSNumber *, ExplorerView *> *_views;
  BOOL _isPumping;
}

+ (instancetype)shared
{
  static ExplorerKitSharedRuntime *shared;
  static dispatch_once_t once;
  dispatch_once(&once, ^{
    shared = [[ExplorerKitSharedRuntime alloc] init];
  });
  return shared;
}

- (instancetype)init
{
  if ((self = [super init])) {
    _views = [NSMapTable strongToWeakObjectsMapTable];
  }
  return self;
}

- (BOOL)createRuntimeIfNeeded
{
  if (_runtime != 0) {
    return YES;
  }
  // Servo views ignore the website-data store identity.
  static const uint8_t storeId[16] = {};
  ExplorerKitWakeContext *wakeContext = [[ExplorerKitWakeContext alloc] init];
  wakeContext.runtime = self;
  ExplorerKitFFIRuntime runtime = 0;
  if (explorerkit_ffi_runtime_create(
          ExplorerKitWake, (__bridge void *)wakeContext, storeId, &runtime) !=
      EXPLORERKIT_FFI_OK) {
    return NO;
  }
  _wakeContext = wakeContext;
  _runtime = runtime;
  return YES;
}

- (ExplorerKitFFIView)createViewFor:(ExplorerView *)view
{
  if (![NSThread isMainThread]) {
    return 0;
  }
  // The second try covers a runtime that a panic retired since the last call.
  for (int attempt = 0; attempt < 2; ++attempt) {
    if (![self createRuntimeIfNeeded]) {
      return 0;
    }
    ExplorerKitFFIView handle = 0;
    ExplorerKitFFIStatus status =
        explorerkit_ffi_view_create(_runtime, EXPLORERKIT_FFI_ENGINE_SERVO, &handle);
    if (status == EXPLORERKIT_FFI_OK) {
      [_views setObject:view forKey:@(handle)];
      return handle;
    }
    if (status != EXPLORERKIT_FFI_STALE_HANDLE && status != EXPLORERKIT_FFI_PANIC) {
      return 0;
    }
    [self retire];
  }
  return 0;
}

- (void)releaseView:(ExplorerKitFFIView)handle nativeLifetime:(id)nativeLifetime
{
  if (handle == 0) {
    return;
  }
  if (![NSThread isMainThread]) {
    dispatch_async(dispatch_get_main_queue(), ^{
      [self releaseView:handle nativeLifetime:nativeLifetime];
    });
    return;
  }
  [_views removeObjectForKey:@(handle)];
  ExplorerKitFFIView view = handle;
  ExplorerKitDestroyHandle(&view, nil, nativeLifetime, explorerkit_ffi_view_destroy);
  if (_views.count == 0) {
    [self destroyRuntime];
  }
}

- (void)destroyRuntime
{
  ExplorerKitDestroyHandle(&_runtime, _wakeContext, nil, explorerkit_ffi_runtime_destroy);
  _wakeContext = nil;
}

- (void)retire
{
  // A panic retired the runtime and every view handle on it. Each view drops
  // its handle and gets a new one on a new runtime the next time it syncs.
  [self destroyRuntime];
  NSArray<ExplorerView *> *views = _views.objectEnumerator.allObjects;
  [_views removeAllObjects];
  for (ExplorerView *view in views) {
    [view runtimeRetired];
  }
}

- (void)pumpRuntime:(ExplorerKitFFIRuntime)runtime
{
  if (runtime == _runtime) {
    [self pump];
  }
}

- (void)pump
{
  if (![NSThread isMainThread]) {
    dispatch_async(dispatch_get_main_queue(), ^{
      [self pump];
    });
    return;
  }
  if (_runtime == 0 || _isPumping) {
    return;
  }

  _isPumping = YES;
  uint8_t *bytes = nullptr;
  size_t length = 0;
  ExplorerKitFFIStatus status = explorerkit_ffi_runtime_update(_runtime, &bytes, &length);
  NSArray *events = nil;
  if (bytes != nullptr) {
    NSData *data = [NSData dataWithBytes:bytes length:length];
    explorerkit_ffi_bytes_free(bytes, length);
    events = ExplorerKitArray([NSJSONSerialization JSONObjectWithData:data options:0 error:nil]);
  }
  for (id entry in events) {
    NSDictionary<NSString *, id> *tagged = ExplorerKitDictionary(entry);
    NSNumber *eventView = [tagged[@"view"] isKindOfClass:NSNumber.class] ? tagged[@"view"] : nil;
    // Receipts for a released view find no ExplorerView and are dropped.
    ExplorerView *view = eventView != nil ? [_views objectForKey:eventView] : nil;
    [view receiveTaggedEvent:ExplorerKitDictionary(tagged[@"event"])];
  }
  _isPumping = NO;
  if (status == EXPLORERKIT_FFI_STALE_HANDLE || status == EXPLORERKIT_FFI_PANIC) {
    [self retire];
  }
}

@end

@implementation ExplorerView {
  ExplorerKitContentView *_explorerContentView;
  NSString *_url;
  NSString *_loadedURL;
  ExplorerKitFFIView _view;
  BOOL _attached;
  BOOL _closed;
  ExplorerKitFFIViewport _viewport;
}

+ (ComponentDescriptorProvider)componentDescriptorProvider
{
  return concreteComponentDescriptorProvider<ExplorerViewComponentDescriptor>();
}

- (instancetype)initWithFrame:(CGRect)frame
{
  if ((self = [super initWithFrame:frame])) {
    _props = ExplorerViewShadowNode::defaultSharedProps();
    [self installAdapterLifetimes];
    [self createViewIfNeeded];
  }
  return self;
}

- (void)installAdapterLifetimes
{
  _explorerContentView = [[ExplorerKitContentView alloc] initWithFrame:self.bounds];
  _explorerContentView.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
  _explorerContentView.explorerView = self;
  self.contentView = _explorerContentView;
}

- (void)dealloc
{
  _explorerContentView.explorerView = nil;
  [self releaseView];
}

- (BOOL)createViewIfNeeded
{
  if (_view == 0) {
    _view = [ExplorerKitSharedRuntime.shared createViewFor:self];
  }
  return _view != 0;
}

- (void)releaseView
{
  [ExplorerKitSharedRuntime.shared releaseView:_view nativeLifetime:_explorerContentView];
  [self runtimeRetired];
  _closed = NO;
}

// Keeps _closed: a sibling's panic must not reopen a page that closed itself.
- (void)runtimeRetired
{
  _view = 0;
  _attached = NO;
  _loadedURL = nil;
}

- (void)handleFailureStatus:(ExplorerKitFFIStatus)status
{
  if (status == EXPLORERKIT_FFI_PANIC) {
    [ExplorerKitSharedRuntime.shared retire];
    _closed = NO;
  } else {
    // One view's failure resets only that view; the next sync creates it again.
    [self releaseView];
  }
}

- (BOOL)resetsViewAfterSurfaceStatus:(ExplorerKitFFIStatus)status
{
  if (status == EXPLORERKIT_FFI_VIEW_FAILED || status == EXPLORERKIT_FFI_RUNTIME_ERROR ||
      status == EXPLORERKIT_FFI_STALE_HANDLE || status == EXPLORERKIT_FFI_PANIC) {
    [self handleFailureStatus:status];
    return YES;
  }
  return NO;
}

- (ExplorerKitFFIViewport)currentViewport
{
  CGFloat scale = _explorerContentView.window.backingScaleFactor
      ?: NSScreen.mainScreen.backingScaleFactor
      ?: 1.0;
  NSSize size = _explorerContentView.bounds.size;
  double width = std::max<CGFloat>(0, size.width) * scale;
  double height = std::max<CGFloat>(0, size.height) * scale;
  ExplorerKitFFIViewport viewport = {};
  viewport.width = static_cast<uint32_t>(
      std::min<double>(std::llround(width), std::numeric_limits<uint32_t>::max()));
  viewport.height = static_cast<uint32_t>(
      std::min<double>(std::llround(height), std::numeric_limits<uint32_t>::max()));
  viewport.scale_factor = scale;
  return viewport;
}

- (void)detachSurface
{
  if (_view == 0 || !_attached) {
    return;
  }
  ExplorerKitFFIStatus status = explorerkit_ffi_view_detach(_view);
  if (status == EXPLORERKIT_FFI_OK) {
    _attached = NO;
  } else if (status == EXPLORERKIT_FFI_BUSY) {
    dispatch_async(dispatch_get_main_queue(), ^{
      [self syncSurface];
    });
  } else {
    [self resetsViewAfterSurfaceStatus:status];
  }
}

- (void)syncSurface
{
  if (![NSThread isMainThread]) {
    dispatch_async(dispatch_get_main_queue(), ^{
      [self syncSurface];
    });
    return;
  }

  ExplorerKitFFIViewport viewport = [self currentViewport];
  if (_explorerContentView.window == nil || viewport.width == 0 || viewport.height == 0) {
    [self detachSurface];
    return;
  }
  if (![self createViewIfNeeded]) {
    return;
  }

  if (!_attached) {
    [self loadURLIfNeededAllowingDetached:YES];
    if (_view == 0) {
      return;
    }
    ExplorerKitFFIStatus status = explorerkit_ffi_view_attach(
        _view, (__bridge void *)_explorerContentView, viewport);
    if (status == EXPLORERKIT_FFI_OK) {
      _attached = YES;
      _viewport = viewport;
      [ExplorerKitSharedRuntime.shared pump];
      [self loadURLIfNeeded];
    } else {
      [self resetsViewAfterSurfaceStatus:status];
    }
    return;
  }

  [self loadURLIfNeeded];
  if (_viewport.width == viewport.width && _viewport.height == viewport.height &&
      _viewport.scale_factor == viewport.scale_factor) {
    return;
  }

  ExplorerKitFFIStatus status = explorerkit_ffi_view_update_viewport(_view, viewport);
  if (status == EXPLORERKIT_FFI_OK) {
    _viewport = viewport;
    [ExplorerKitSharedRuntime.shared pump];
  } else {
    [self resetsViewAfterSurfaceStatus:status];
  }
}

- (void)updateLayoutMetrics:(const LayoutMetrics &)layoutMetrics
           oldLayoutMetrics:(const LayoutMetrics &)oldLayoutMetrics
{
  [super updateLayoutMetrics:layoutMetrics oldLayoutMetrics:oldLayoutMetrics];
  [self syncSurface];
}

- (void)updateProps:(Props::Shared const &)props oldProps:(Props::Shared const &)oldProps
{
  [super updateProps:props oldProps:oldProps];
  const auto &viewProps = *std::static_pointer_cast<const ExplorerViewProps>(props);
  _url = [NSString stringWithUTF8String:viewProps.url.c_str()] ?: @"";
  [self syncSurface];
}

- (void)handleCommand:(const NSString *)commandName args:(const NSArray *)args
{
  RCTExplorerViewHandleCommand(self, commandName, args);
}

- (void)sendControllerCommand:(NSString *)commandJson
{
  [self dispatchControllerCommand:commandJson];
}

- (ExplorerKitFFIStatus)dispatchControllerCommand:(NSString *)commandJson
{
  if (_closed) {
    // A page that closed itself stays blank, new URLs included, as before ExplorerKitFFI.
    return EXPLORERKIT_FFI_STALE_HANDLE;
  }
  if (![self createViewIfNeeded] || commandJson.length == 0) {
    return EXPLORERKIT_FFI_INVALID_ARGUMENT;
  }
  NSData *bytes = [commandJson dataUsingEncoding:NSUTF8StringEncoding];
  if (bytes.length == 0) {
    return EXPLORERKIT_FFI_INVALID_ARGUMENT;
  }
  ExplorerKitFFIStatus status = explorerkit_ffi_view_dispatch_command(
      _view, static_cast<const uint8_t *>(bytes.bytes), bytes.length);
  if (status == EXPLORERKIT_FFI_OK) {
    [ExplorerKitSharedRuntime.shared pump];
  } else if (status == EXPLORERKIT_FFI_STALE_HANDLE || status == EXPLORERKIT_FFI_PANIC) {
    [self handleFailureStatus:status];
  }
  return status;
}

- (void)loadURLIfNeeded
{
  [self loadURLIfNeededAllowingDetached:NO];
}

- (void)loadURLIfNeededAllowingDetached:(BOOL)allowDetached
{
  if ((!allowDetached && !_attached) ||
      _url == nil || [_loadedURL isEqualToString:_url] ||
      ![self createViewIfNeeded]) {
    return;
  }
  NSData *data = [NSJSONSerialization dataWithJSONObject:@{
    @"version" : @1,
    @"command" : @"loadUrl",
    @"url" : _url,
  } options:0 error:nil];
  NSString *command = [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
  if ([self dispatchControllerCommand:command] == EXPLORERKIT_FFI_OK) {
    _loadedURL = [_url copy];
  }
}

- (void)dispatchInput:(ExplorerKitFFIInput)input
{
  if (_view == 0 || !_attached || _closed) {
    return;
  }
  ExplorerKitFFIStatus status = explorerkit_ffi_view_dispatch_input(_view, input);
  if (status == EXPLORERKIT_FFI_OK) {
    [ExplorerKitSharedRuntime.shared pump];
  } else if (status == EXPLORERKIT_FFI_STALE_HANDLE || status == EXPLORERKIT_FFI_PANIC) {
    [self handleFailureStatus:status];
  }
}

- (void)receiveTaggedEvent:(NSDictionary<NSString *, id> *)event
{
  if ([ExplorerKitString(event[@"name"]) isEqualToString:@"closed"]) {
    _closed = YES;
  }
  [self receiveEvent:event];
}

- (void)prepareForRecycle
{
  [super prepareForRecycle];
  [_explorerContentView resetTextInput];
  _url = nil;
  _explorerContentView.explorerView = nil;
  [self releaseView];
  [self installAdapterLifetimes];
}

- (void)setCursorForName:(NSString *)name
{
  NSCursor *cursor = NSCursor.arrowCursor;
  if ([name isEqualToString:@"pointer"]) {
    cursor = NSCursor.pointingHandCursor;
  } else if ([name isEqualToString:@"text"] || [name isEqualToString:@"vertical-text"]) {
    cursor = NSCursor.IBeamCursor;
  } else if ([name isEqualToString:@"crosshair"]) {
    cursor = NSCursor.crosshairCursor;
  } else if ([name isEqualToString:@"grab"]) {
    cursor = NSCursor.openHandCursor;
  } else if ([name isEqualToString:@"grabbing"]) {
    cursor = NSCursor.closedHandCursor;
  } else if ([name containsString:@"ew-resize"] || [name isEqualToString:@"e-resize"] ||
             [name isEqualToString:@"w-resize"] || [name isEqualToString:@"col-resize"]) {
    cursor = NSCursor.resizeLeftRightCursor;
  } else if ([name containsString:@"ns-resize"] || [name isEqualToString:@"n-resize"] ||
             [name isEqualToString:@"s-resize"] || [name isEqualToString:@"row-resize"]) {
    cursor = NSCursor.resizeUpDownCursor;
  } else if ([name isEqualToString:@"not-allowed"] || [name isEqualToString:@"no-drop"]) {
    cursor = NSCursor.operationNotAllowedCursor;
  }
  [cursor set];
}

- (void)receiveEvent:(NSDictionary<NSString *, id> *)event
{
  NSString *name = ExplorerKitString(event[@"name"]);
  NSDictionary<NSString *, id> *payload = ExplorerKitDictionary(event[@"payload"]);
  if (name == nil || payload == nil || _eventEmitter == nullptr) {
    return;
  }

  auto emitter = std::static_pointer_cast<const ExplorerViewEventEmitter>(_eventEmitter);
  if ([name isEqualToString:@"urlChanged"]) {
    emitter->onUrlChanged({.url = ExplorerKitStdString(payload[@"url"])});
  } else if ([name isEqualToString:@"pageTitleChanged"]) {
    emitter->onPageTitleChanged({.title = ExplorerKitStdString(payload[@"title"])});
  } else if ([name isEqualToString:@"statusTextChanged"]) {
    emitter->onStatusTextChanged({.status = ExplorerKitStdString(payload[@"status"])});
  } else if ([name isEqualToString:@"loadStatusChanged"]) {
    emitter->onLoadStatusChanged({
        .status = ExplorerKitStdString(payload[@"status"]),
    });
  } else if ([name isEqualToString:@"historyChanged"]) {
    std::vector<std::string> entries;
    for (id entry in ExplorerKitArray(payload[@"entries"])) {
      if ([entry isKindOfClass:NSString.class]) {
        entries.push_back(ExplorerKitStdString(entry));
      }
    }
    emitter->onHistoryChanged({
        .entries = entries,
        .current = ExplorerKitInt(payload[@"current"]),
        .canGoBack = static_cast<bool>(ExplorerKitBool(payload[@"canGoBack"])),
        .canGoForward = static_cast<bool>(ExplorerKitBool(payload[@"canGoForward"])),
    });
  } else if ([name isEqualToString:@"focusChanged"]) {
    emitter->onFocusChanged({
        .isFocused = static_cast<bool>(ExplorerKitBool(payload[@"isFocused"])),
    });
  } else if ([name isEqualToString:@"cursorChanged"]) {
    NSString *cursor = ExplorerKitString(payload[@"cursor"]) ?: @"default";
    [self setCursorForName:cursor];
    emitter->onCursorChanged({.cursor = ExplorerKitStdString(cursor)});
  } else if ([name isEqualToString:@"fullscreenChanged"]) {
    emitter->onFullscreenChanged({
        .isFullscreen = static_cast<bool>(ExplorerKitBool(payload[@"isFullscreen"])),
    });
  } else if ([name isEqualToString:@"closed"]) {
    emitter->onClosed({});
  } else if ([name isEqualToString:@"crashed"]) {
    emitter->onCrashed({
        .reason = ExplorerKitStdString(payload[@"reason"]),
        .backtrace = ExplorerKitStdString(payload[@"backtrace"]),
    });
  } else if ([name isEqualToString:@"error"]) {
    emitter->onError({
        .code = ExplorerKitInt(payload[@"code"]),
        .message = ExplorerKitStdString(payload[@"message"]),
    });
  } else if ([name isEqualToString:@"javascriptEvaluationResult"]) {
    emitter->onJavaScriptEvaluationResult({
        .evaluationId = ExplorerKitStdString(payload[@"evaluationId"]),
        .ok = static_cast<bool>(ExplorerKitBool(payload[@"ok"])),
        .valueJson = ExplorerKitStdString(payload[@"valueJson"]),
        .errorType = ExplorerKitStdString(payload[@"errorType"]),
    });
  }
}

@end

extern "C" Class<RCTComponentViewProtocol> ExplorerViewCls(void)
{
  return ExplorerView.class;
}
