#include <string>
#include <vector>

#import <ExplorerKitFFI/ExplorerKitFFI.h>
#import <UIKit/UIKit.h>

#import <React/RCTViewComponentView.h>
#import <react/renderer/components/ExplorerViewSpec/ComponentDescriptors.h>
#import <react/renderer/components/ExplorerViewSpec/EventEmitters.h>
#import <react/renderer/components/ExplorerViewSpec/Props.h>
#import <react/renderer/components/ExplorerViewSpec/RCTComponentViewHelpers.h>

// Written against contract 3: a NULL store_id selects WebKit's default store.
static_assert(EXPLORERKIT_FFI_CONTRACT == 3, "ExplorerView.mm targets ExplorerKitFFI contract 3");

// Implemented in ExplorerWebView.swift. It drives the system web view through
// ExplorerKitFFI; this file is only the Fabric shell around it.
@interface EKExplorerWebView : UIView
@property (nonatomic, copy) NSString *url;
@property (nonatomic, assign) BOOL useReactNativeJavaScriptDialogs;
@property (nonatomic, assign) BOOL useReactNativeOnShouldStartLoadWithRequest;
@property (nonatomic, copy, nullable) BOOL (^onEvent)(NSString *name, NSDictionary<NSString *, id> *payload);
- (void)sendControllerCommand:(NSString *)commandJson;
- (void)prepareForRecycle;
@end

using namespace facebook::react;

static std::string ExplorerKitStdString(id value)
{
  return [value isKindOfClass:NSString.class] ? std::string([(NSString *)value UTF8String] ?: "") : std::string();
}

static BOOL ExplorerKitBool(id value)
{
  return [value isKindOfClass:NSNumber.class] && [(NSNumber *)value boolValue];
}

static int ExplorerKitInt(id value)
{
  return [value isKindOfClass:NSNumber.class] ? [(NSNumber *)value intValue] : 0;
}

@interface ExplorerView : RCTViewComponentView <RCTExplorerViewViewProtocol>
@end

@implementation ExplorerView {
  EKExplorerWebView *_webView;
}

+ (ComponentDescriptorProvider)componentDescriptorProvider
{
  return concreteComponentDescriptorProvider<ExplorerViewComponentDescriptor>();
}

- (instancetype)initWithFrame:(CGRect)frame
{
  if ((self = [super initWithFrame:frame])) {
    _webView = [[EKExplorerWebView alloc] initWithFrame:self.bounds];
    _webView.autoresizingMask = UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight;
    __weak __typeof(self) weakSelf = self;
    _webView.onEvent = ^BOOL(NSString *name, NSDictionary<NSString *, id> *payload) {
      return [weakSelf emitEvent:name payload:payload];
    };
    self.contentView = _webView;
  }
  return self;
}

- (void)updateProps:(Props::Shared const &)props oldProps:(Props::Shared const &)oldProps
{
  const auto &newViewProps = *std::static_pointer_cast<const ExplorerViewProps>(props);
  _webView.useReactNativeJavaScriptDialogs = newViewProps.useReactNativeJavaScriptDialogs;
  _webView.useReactNativeOnShouldStartLoadWithRequest = newViewProps.useReactNativeOnShouldStartLoadWithRequest;
  _webView.url = [NSString stringWithUTF8String:newViewProps.url.c_str()] ?: @"";

  [super updateProps:props oldProps:oldProps];
}

- (void)handleCommand:(const NSString *)commandName args:(const NSArray *)args
{
  RCTExplorerViewHandleCommand(self, commandName, args);
}

- (void)sendControllerCommand:(NSString *)commandJson
{
  [_webView sendControllerCommand:commandJson];
}

- (void)prepareForRecycle
{
  [super prepareForRecycle];
  [_webView prepareForRecycle];
}

// Turns one boundary event into its React Native event. Returns whether a
// listener could take it, so the Swift view answers WebKit's default otherwise.
- (BOOL)emitEvent:(NSString *)name payload:(NSDictionary<NSString *, id> *)payload
{
  if (_eventEmitter == nullptr) {
    return NO;
  }

  auto emitter = std::static_pointer_cast<const ExplorerViewEventEmitter>(_eventEmitter);
  if ([name isEqualToString:@"urlChanged"]) {
    emitter->onUrlChanged({.url = ExplorerKitStdString(payload[@"url"])});
  } else if ([name isEqualToString:@"pageTitleChanged"]) {
    emitter->onPageTitleChanged({.title = ExplorerKitStdString(payload[@"title"])});
  } else if ([name isEqualToString:@"loadStatusChanged"]) {
    emitter->onLoadStatusChanged({.status = ExplorerKitStdString(payload[@"status"])});
  } else if ([name isEqualToString:@"historyChanged"]) {
    std::vector<std::string> entries;
    NSArray *values = [payload[@"entries"] isKindOfClass:NSArray.class] ? payload[@"entries"] : @[];
    for (id entry in values) {
      entries.push_back(ExplorerKitStdString(entry));
    }
    emitter->onHistoryChanged({
        .entries = entries,
        .current = ExplorerKitInt(payload[@"current"]),
        .canGoBack = static_cast<bool>(ExplorerKitBool(payload[@"canGoBack"])),
        .canGoForward = static_cast<bool>(ExplorerKitBool(payload[@"canGoForward"])),
    });
  } else if ([name isEqualToString:@"focusChanged"]) {
    emitter->onFocusChanged({.isFocused = static_cast<bool>(ExplorerKitBool(payload[@"isFocused"]))});
  } else if ([name isEqualToString:@"javascriptEvaluationResult"]) {
    emitter->onJavaScriptEvaluationResult({
        .evaluationId = ExplorerKitStdString(payload[@"evaluationId"]),
        .ok = static_cast<bool>(ExplorerKitBool(payload[@"ok"])),
        .valueJson = ExplorerKitStdString(payload[@"valueJson"]),
        .errorType = ExplorerKitStdString(payload[@"errorType"]),
    });
  } else if ([name isEqualToString:@"navigationRequested"]) {
    emitter->onShouldStartLoadWithRequestRequested({
        .navigationId = ExplorerKitStdString(payload[@"navigationId"]),
        .url = ExplorerKitStdString(payload[@"url"]),
    });
  } else if ([name isEqualToString:@"simpleDialogRequested"]) {
    emitter->onJavaScriptDialogRequested({
        .dialogId = ExplorerKitStdString(payload[@"dialogId"]),
        .kind = ExplorerKitStdString(payload[@"kind"]),
        .message = ExplorerKitStdString(payload[@"message"]),
        .defaultValue = ExplorerKitStdString(payload[@"defaultValue"]),
    });
  } else if ([name isEqualToString:@"simpleDialogDismissed"]) {
    emitter->onJavaScriptDialogDismissed({.dialogId = ExplorerKitStdString(payload[@"dialogId"])});
  } else if ([name isEqualToString:@"popupRequested"]) {
    emitter->onCreateNewWebViewRequested({
        .parentWebViewId = ExplorerKitStdString(payload[@"parentWebViewId"]),
        .parentUrl = ExplorerKitStdString(payload[@"parentUrl"]),
        .targetUrl = ExplorerKitStdString(payload[@"targetUrl"]),
        .windowFeatures = ExplorerKitStdString(payload[@"windowFeatures"]),
        .policy = ExplorerKitStdString(payload[@"policy"]),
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
  }
  return YES;
}

@end

Class<RCTComponentViewProtocol> ExplorerViewCls(void)
{
  return ExplorerView.class;
}
