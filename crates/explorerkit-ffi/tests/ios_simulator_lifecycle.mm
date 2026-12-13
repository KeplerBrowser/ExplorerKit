// ExplorerKitFFI iOS simulator lifecycle. Calls only ExplorerKitFFI.h.
// Built and run by run_ios_simulator_lifecycle.sh; see docs/reference/testing.md.
#import <UIKit/UIKit.h>

#include "ExplorerKitFFI.h"

#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>

#include <atomic>
#include <cstdio>
#include <cstring>
#include <string>
#include <thread>

static_assert(EXPLORERKIT_FFI_CONTRACT == 3);

static std::atomic<int> gWakes{0};
static std::atomic<int> gWakesOffMain{0};
static int gFailures = 0;
static NSMutableArray<NSDictionary *> *gEvents;
static NSMutableArray<NSString *> *gRequests;
static NSString *gBase;
static ExplorerKitFFIRuntime gRuntime = 0;
static int gEvaluation = 0;

static void Pass(NSString *check) { printf("EXPLORERKIT_IOS_FFI PASS %s\n", check.UTF8String); fflush(stdout); }
static void Fail(NSString *check, NSString *detail) {
  gFailures += 1;
  printf("EXPLORERKIT_IOS_FFI FAIL %s: %s\n", check.UTF8String, detail.UTF8String);
  fflush(stdout);
}
static void Check(NSString *check, BOOL ok, NSString *detail) { ok ? Pass(check) : Fail(check, detail); }

static NSString *LastError() {
  char buffer[1024];
  explorerkit_ffi_copy_last_error(buffer, sizeof buffer);
  return [NSString stringWithUTF8String:buffer] ?: @"";
}

static BOOL ExpectStatus(NSString *operation, ExplorerKitFFIStatus actual, ExplorerKitFFIStatus expected) {
  if (actual == expected) {
    return YES;
  }
  Fail(operation, [NSString stringWithFormat:@"expected status %u, got %u: %@", expected, actual, LastError()]);
  return NO;
}

static void Wake(void *, ExplorerKitFFIRuntime) noexcept {
  gWakes += 1;
  if (![NSThread isMainThread]) {
    gWakesOffMain += 1;
  }
}

// A small HTTP server for the fixtures, so WebKit loads them over HTTP.
static NSString *Serve(NSDictionary<NSString *, NSData *> *pages) {
  int listener = socket(AF_INET, SOCK_STREAM, 0);
  int one = 1;
  setsockopt(listener, SOL_SOCKET, SO_REUSEADDR, &one, sizeof one);
  sockaddr_in address{};
  address.sin_family = AF_INET;
  address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
  bind(listener, reinterpret_cast<sockaddr *>(&address), sizeof address);
  listen(listener, 16);
  socklen_t length = sizeof address;
  getsockname(listener, reinterpret_cast<sockaddr *>(&address), &length);
  std::thread([listener, pages] {
    for (;;) {
      int client = accept(listener, nullptr, nullptr);
      if (client < 0) {
        continue;
      }
      // One thread per connection: WebKit may open a connection before it sends a request.
      std::thread([client, pages] {
      char request[4096] = {};
      ssize_t read = recv(client, request, sizeof request - 1, 0);
      std::string line(request, read > 0 ? static_cast<size_t>(read) : 0);
      std::string path = "/";
      size_t start = line.find(' ');
      if (start != std::string::npos) {
        size_t end = line.find(' ', start + 1);
        path = line.substr(start + 1, end - start - 1);
      }
      NSString *full = [NSString stringWithUTF8String:path.c_str()];
      @synchronized(gRequests) {
        [gRequests addObject:full];
      }
      NSString *route = [full componentsSeparatedByString:@"?"].firstObject;
      NSData *body = pages[route];
      NSString *type = [route hasSuffix:@".css"] ? @"text/css" : @"text/html; charset=utf-8";
      NSString *head = body
          ? [NSString stringWithFormat:@"HTTP/1.1 200 OK\r\nContent-Type: %@\r\nContent-Length: %lu\r\nConnection: close\r\n\r\n", type, (unsigned long)body.length]
          : @"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
      send(client, head.UTF8String, strlen(head.UTF8String), 0);
      if (body) {
        send(client, body.bytes, body.length, 0);
      }
      close(client);
      }).detach();
    }
  }).detach();
  return [NSString stringWithFormat:@"http://127.0.0.1:%d", ntohs(address.sin_port)];
}

static void Pump() {
  [[NSRunLoop currentRunLoop] runMode:NSDefaultRunLoopMode beforeDate:[NSDate dateWithTimeIntervalSinceNow:0.05]];
  uint8_t *bytes = nullptr;
  size_t length = 0;
  ExplorerKitFFIStatus status = explorerkit_ffi_runtime_update(gRuntime, &bytes, &length);
  if (status != EXPLORERKIT_FFI_OK) {
    printf("EXPLORERKIT_IOS_FFI update status %u: %s\n", status, LastError().UTF8String);
  }
  if (bytes != nullptr) {
    NSData *data = [NSData dataWithBytes:bytes length:length];
    explorerkit_ffi_bytes_free(bytes, length);
    NSArray *events = [NSJSONSerialization JSONObjectWithData:data options:0 error:nil];
    if (![events isKindOfClass:NSArray.class]) {
      Fail(@"update JSON", [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding]);
      return;
    }
    [gEvents addObjectsFromArray:events];
  }
}

static NSDictionary *Payload(NSDictionary *tagged) { return tagged[@"event"][@"payload"]; }
static NSString *Name(NSDictionary *tagged) { return tagged[@"event"][@"name"]; }

// The first event for view that matches. It consumes only that event, or with through every
// event before it too.
static NSDictionary *WaitEvent(ExplorerKitFFIView view, NSString *what, BOOL through, BOOL (^match)(NSString *, NSDictionary *)) {
  NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:15];
  for (;;) {
    for (NSUInteger index = 0; index < gEvents.count; index++) {
      NSDictionary *tagged = gEvents[index];
      if ([tagged[@"view"] unsignedLongLongValue] == view && match(Name(tagged), Payload(tagged))) {
        if (through) {
          [gEvents removeObjectsInRange:NSMakeRange(0, index + 1)];
        } else {
          [gEvents removeObjectAtIndex:index];
        }
        return tagged;
      }
    }
    if (deadline.timeIntervalSinceNow < 0) {
      Fail(what, [NSString stringWithFormat:@"timed out; requests: %@; events: %@", gRequests, gEvents]);
      return nil;
    }
    Pump();
  }
}

static NSDictionary *Wait(ExplorerKitFFIView view, NSString *what, BOOL (^match)(NSString *, NSDictionary *)) {
  return WaitEvent(view, what, NO, match);
}

static ExplorerKitFFIStatus Command(ExplorerKitFFIView view, NSDictionary *command) {
  NSMutableDictionary *envelope = [command mutableCopy];
  envelope[@"version"] = @1;
  NSData *json = [NSJSONSerialization dataWithJSONObject:envelope options:0 error:nil];
  return explorerkit_ffi_view_dispatch_command(view, static_cast<const uint8_t *>(json.bytes), json.length);
}

static NSString *Evaluate(ExplorerKitFFIView view, NSString *script) {
  NSString *identifier = [NSString stringWithFormat:@"evaluation-%d", ++gEvaluation];
  if (!ExpectStatus(@"evaluate", Command(view, @{@"command" : @"evaluateJavaScript", @"evaluationId" : identifier, @"script" : script}), EXPLORERKIT_FFI_OK)) {
    return nil;
  }
  NSDictionary *result = Wait(view, [@"evaluation " stringByAppendingString:script], ^BOOL(NSString *name, NSDictionary *payload) {
    return [name isEqualToString:@"javascriptEvaluationResult"] && [payload[@"evaluationId"] isEqualToString:identifier];
  });
  // valueJson is a typed value, such as {"type":"string","value":"..."}.
  id json = Payload(result)[@"valueJson"];
  NSDictionary *typed = [json isKindOfClass:NSString.class]
      ? [NSJSONSerialization JSONObjectWithData:[json dataUsingEncoding:NSUTF8StringEncoding] options:0 error:nil]
      : nil;
  id value = [typed isKindOfClass:NSDictionary.class] ? typed[@"value"] : nil;
  return value ? [NSString stringWithFormat:@"%@", value] : [NSString stringWithFormat:@"%@", Payload(result)];
}

static void Click(ExplorerKitFFIView view, NSString *element) {
  // Clicked from a timer, so the evaluation returns before a dialog blocks the page.
  Evaluate(view, [NSString stringWithFormat:@"setTimeout(() => document.getElementById('%@').click()), true", element]);
}

static BOOL WaitTitle(ExplorerKitFFIView view, NSString *title) {
  return Wait(view, [@"title " stringByAppendingString:title], ^BOOL(NSString *name, NSDictionary *payload) {
    return [name isEqualToString:@"pageTitleChanged"] && [payload[@"title"] isEqual:title];
  }) != nil;
}

static BOOL WaitComplete(ExplorerKitFFIView view, NSString *what) {
  return Wait(view, what, ^BOOL(NSString *name, NSDictionary *payload) {
    return [name isEqualToString:@"loadStatusChanged"] && [payload[@"status"] isEqual:@"Complete"];
  }) != nil;
}

static BOOL Load(ExplorerKitFFIView view, NSString *path) {
  NSString *url = [gBase stringByAppendingString:path];
  if (!ExpectStatus([@"load " stringByAppendingString:path], Command(view, @{@"command" : @"loadUrl", @"url" : url}), EXPLORERKIT_FFI_OK)) {
    return NO;
  }
  // An earlier navigation, such as the first about:blank, can still complete: wait until the
  // completed document is this page.
  for (int attempt = 0; attempt < 5; attempt++) {
    if (!WaitComplete(view, [@"loaded " stringByAppendingString:path])) {
      return NO;
    }
    NSString *location = Evaluate(view, @"location.href");
    if ([location isEqualToString:url]) {
      return YES;
    }
  }
  Fail([@"loaded " stringByAppendingString:path], @"the page never completed");
  return NO;
}

static void Scenario(UIView *root) {
  NSBundle *bundle = NSBundle.mainBundle;
  NSMutableDictionary<NSString *, NSData *> *pages = [NSMutableDictionary dictionary];
  for (NSString *path in @[ @"/smoke/policy.html", @"/smoke/index.html", @"/smoke/history-start.html", @"/smoke/assets/smoke.css", @"/controls/dialogs.html" ]) {
    pages[path] = [NSData dataWithContentsOfFile:[bundle.resourcePath stringByAppendingPathComponent:[@"fixtures" stringByAppendingString:path]]];
    if (pages[path] == nil) {
      Fail(@"fixtures", path);
    }
  }
  // A prompt left open at teardown reports what it returned.
  pages[@"/teardown.html"] = [@"<!doctype html><title>Teardown</title><button id=\"ask\" onclick=\"const value = prompt('Left open at teardown', 'pending'); navigator.sendBeacon('/teardown-result?value=' + encodeURIComponent(String(value)))\">Ask</button>" dataUsingEncoding:NSUTF8StringEncoding];
  gBase = Serve(pages);

  static const uint8_t storeId[16] = {0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42, 0x42};

  // Threads: a call off the main thread changes nothing.
  __block ExplorerKitFFIStatus offMain = EXPLORERKIT_FFI_OK;
  __block ExplorerKitFFIRuntime offMainRuntime = 7;
  dispatch_semaphore_t done = dispatch_semaphore_create(0);
  dispatch_async(dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
    offMain = explorerkit_ffi_runtime_create(Wake, nullptr, storeId, &offMainRuntime);
    dispatch_semaphore_signal(done);
  });
  dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
  Check(@"wrong thread", offMain == EXPLORERKIT_FFI_WRONG_THREAD && offMainRuntime == 0, [NSString stringWithFormat:@"status %u runtime %llu", offMain, offMainRuntime]);

  // A NULL store_id selects WebKit's default store: a view on it attaches and loads a page.
  {
    CGFloat scale = root.window.screen.scale;
    ExplorerKitFFIViewport viewport{0, 0, static_cast<uint32_t>(root.bounds.size.width * scale), static_cast<uint32_t>(root.bounds.size.height * scale), static_cast<float>(scale)};
    ExplorerKitFFIView defaultStoreView = 0;
    BOOL loaded = ExpectStatus(@"create default-store runtime", explorerkit_ffi_runtime_create(Wake, nullptr, nullptr, &gRuntime), EXPLORERKIT_FFI_OK) &&
                  ExpectStatus(@"create default-store view", explorerkit_ffi_view_create(gRuntime, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW, &defaultStoreView), EXPLORERKIT_FFI_OK) &&
                  ExpectStatus(@"attach default-store view", explorerkit_ffi_view_attach(defaultStoreView, (__bridge void *)root, viewport), EXPLORERKIT_FFI_OK) &&
                  Load(defaultStoreView, @"/smoke/index.html") &&
                  ExpectStatus(@"destroy default-store view", explorerkit_ffi_view_destroy(defaultStoreView), EXPLORERKIT_FFI_OK) &&
                  ExpectStatus(@"destroy default-store runtime", explorerkit_ffi_runtime_destroy(gRuntime), EXPLORERKIT_FFI_OK);
    gRuntime = 0;
    [gEvents removeAllObjects];
    Check(@"default store", loaded && root.subviews.count == 0, [NSString stringWithFormat:@"%@", root.subviews]);
    if (!loaded) {
      return;
    }
  }

  if (!ExpectStatus(@"create runtime", explorerkit_ffi_runtime_create(Wake, nullptr, storeId, &gRuntime), EXPLORERKIT_FFI_OK)) {
    return;
  }

  // Engines: Servo is not on iOS; there is no default engine.
  ExplorerKitFFIView view = 0;
  ExplorerKitFFIView refused = 9;
  Check(@"servo unsupported",
        explorerkit_ffi_view_create(gRuntime, EXPLORERKIT_FFI_ENGINE_SERVO, &refused) == EXPLORERKIT_FFI_UNSUPPORTED && refused == 0,
        LastError());
  Check(@"unknown engine", explorerkit_ffi_view_create(gRuntime, 0, &refused) == EXPLORERKIT_FFI_INVALID_ARGUMENT, LastError());
  if (!ExpectStatus(@"create view", explorerkit_ffi_view_create(gRuntime, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW, &view), EXPLORERKIT_FFI_OK)) {
    return;
  }

  CGRect bounds = root.bounds;
  CGFloat scale = root.window.screen.scale;
  ExplorerKitFFIViewport viewport{0, 0, static_cast<uint32_t>(bounds.size.width * scale), static_cast<uint32_t>(bounds.size.height * scale), static_cast<float>(scale)};
  void *parent = (__bridge void *)root;
  if (!ExpectStatus(@"attach", explorerkit_ffi_view_attach(view, parent, viewport), EXPLORERKIT_FFI_OK)) {
    return;
  }
  Check(@"attached again", explorerkit_ffi_view_attach(view, parent, viewport) == EXPLORERKIT_FFI_INVALID_ARGUMENT, LastError());
  Check(@"web view in parent", root.subviews.count == 1, [NSString stringWithFormat:@"%@", root.subviews]);
  if (!Wait(view, @"surfaceAttached", ^BOOL(NSString *name, NSDictionary *) { return [name isEqualToString:@"surfaceAttached"]; })) {
    return;
  }
  Pass(@"attach");

  if (!Load(view, @"/smoke/policy.html")) {
    return;
  }
  Pass(@"load");

  ExplorerKitFFIInput focus{};
  focus.kind = 6;
  focus.is_focused = 1;
  Check(@"input unsupported", explorerkit_ffi_view_dispatch_input(view, focus) == EXPLORERKIT_FFI_UNSUPPORTED, LastError());

  // Navigation requests wait for the app's answer.
  Click(view, @"policy-denied-http-link");
  NSDictionary *denied = Wait(view, @"navigation request (deny)", ^BOOL(NSString *name, NSDictionary *payload) {
    return [name isEqualToString:@"navigationRequested"] && [payload[@"url"] containsString:@"blocked-by-policy"];
  });
  if (denied == nil) {
    return;
  }
  ExpectStatus(@"resolve deny", Command(view, @{@"command" : @"resolveNavigationRequest", @"navigationId" : Payload(denied)[@"navigationId"], @"allow" : @NO}), EXPLORERKIT_FFI_OK);
  NSString *location = Evaluate(view, @"location.pathname");
  Check(@"navigation deny", [location containsString:@"/smoke/policy.html"], location ?: @"");

  Click(view, @"policy-allowed-link");
  NSDictionary *allowed = Wait(view, @"navigation request (allow)", ^BOOL(NSString *name, NSDictionary *payload) {
    return [name isEqualToString:@"navigationRequested"] && [payload[@"url"] containsString:@"history-start.html"];
  });
  if (allowed == nil) {
    return;
  }
  ExpectStatus(@"resolve allow", Command(view, @{@"command" : @"resolveNavigationRequest", @"navigationId" : Payload(allowed)[@"navigationId"], @"allow" : @YES}), EXPLORERKIT_FFI_OK);
  if (Wait(view, @"allowed url", ^BOOL(NSString *name, NSDictionary *payload) {
        return [name isEqualToString:@"urlChanged"] && [payload[@"url"] containsString:@"history-start.html?from=policy-allowed"];
      }) && WaitComplete(view, @"allowed load")) {
    Pass(@"navigation allow");
  }

  // The viewport sets the frame in points.
  ExplorerKitFFIViewport narrow = viewport;
  narrow.width = viewport.width / 2;
  ExpectStatus(@"update viewport", explorerkit_ffi_view_update_viewport(view, narrow), EXPLORERKIT_FFI_OK);
  NSString *width = Evaluate(view, @"innerWidth");
  long expected = lround(narrow.width / scale);
  Check(@"viewport", width.integerValue == expected, [NSString stringWithFormat:@"%@ for %ld points", width, expected]);

  // Page dialogs wait for the app, and the page sees each answer.
  if (!Load(view, @"/controls/dialogs.html")) {
    return;
  }
  NSArray *dialogs = @[
    @[ @"alert-button", @"alert", @YES, [NSNull null], @"Alert completed" ],
    @[ @"confirm-button", @"confirm", @YES, [NSNull null], @"Confirm accepted" ],
    @[ @"confirm-button", @"confirm", @NO, [NSNull null], @"Confirm cancelled" ],
    @[ @"prompt-button", @"prompt", @YES, @"ExplorerKit", @"Prompt returned: ExplorerKit" ],
  ];
  for (NSArray *dialog in dialogs) {
    Click(view, dialog[0]);
    NSDictionary *request = Wait(view, [@"dialog " stringByAppendingString:dialog[1]], ^BOOL(NSString *name, NSDictionary *payload) {
      return [name isEqualToString:@"simpleDialogRequested"] && [payload[@"kind"] isEqual:dialog[1]];
    });
    if (request == nil) {
      return;
    }
    NSMutableDictionary *answer = [@{@"command" : @"resolveSimpleDialog", @"dialogId" : Payload(request)[@"dialogId"], @"confirmed" : dialog[2]} mutableCopy];
    if (dialog[3] != [NSNull null]) {
      answer[@"promptValue"] = dialog[3];
    }
    ExpectStatus(@"resolve dialog", Command(view, answer), EXPLORERKIT_FFI_OK);
    if (WaitTitle(view, [@"Dialog fixture: " stringByAppendingString:dialog[4]])) {
      Pass([@"dialog " stringByAppendingString:dialog[4]]);
    }
  }

  // A sibling view: each view's events carry its own handle.
  ExplorerKitFFIView sibling = 0;
  ExpectStatus(@"create sibling", explorerkit_ffi_view_create(gRuntime, EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW, &sibling), EXPLORERKIT_FFI_OK);
  ExpectStatus(@"attach sibling", explorerkit_ffi_view_attach(sibling, parent, narrow), EXPLORERKIT_FFI_OK);
  [gEvents removeAllObjects];
  if (!Load(sibling, @"/teardown.html")) {
    return;
  }
  BOOL crossed = NO;
  for (NSDictionary *tagged in gEvents) {
    if ([tagged[@"view"] unsignedLongLongValue] == view && [Name(tagged) isEqualToString:@"urlChanged"]) {
      crossed = YES;
    }
  }
  Check(@"events tagged per view", !crossed, [NSString stringWithFormat:@"%@", gEvents]);

  // A view destroyed with its prompt open: its receipt arrives under its old handle, and
  // WebKit's completion handler runs.
  Click(sibling, @"ask");
  NSDictionary *open = Wait(sibling, @"teardown prompt", ^BOOL(NSString *name, NSDictionary *payload) {
    return [name isEqualToString:@"simpleDialogRequested"] && [payload[@"kind"] isEqual:@"prompt"];
  });
  if (open == nil) {
    return;
  }
  ExpectStatus(@"destroy sibling", explorerkit_ffi_view_destroy(sibling), EXPLORERKIT_FFI_OK);
  Check(@"destroyed handle stale", explorerkit_ffi_view_detach(sibling) == EXPLORERKIT_FFI_STALE_HANDLE, LastError());
  NSString *dialogId = Payload(open)[@"dialogId"];
  if (Wait(sibling, @"teardown receipt", ^BOOL(NSString *name, NSDictionary *payload) {
        return [name isEqualToString:@"simpleDialogDismissed"] && [payload[@"dialogId"] isEqual:dialogId];
      })) {
    Pass(@"teardown receipt");
  }
  NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:15];
  BOOL returned = NO;
  while (!returned && deadline.timeIntervalSinceNow > 0) {
    Pump();
    @synchronized(gRequests) {
      returned = [gRequests containsObject:@"/teardown-result?value=null"];
    }
  }
  Check(@"teardown completion", returned, [NSString stringWithFormat:@"%@", gRequests]);
  Check(@"sibling left the parent", root.subviews.count == 1, [NSString stringWithFormat:@"%@", root.subviews]);

  // Detach and reattach keep the view working.
  ExpectStatus(@"detach", explorerkit_ffi_view_detach(view), EXPLORERKIT_FFI_OK);
  Check(@"detached", root.subviews.count == 0, [NSString stringWithFormat:@"%@", root.subviews]);
  ExpectStatus(@"detach again", explorerkit_ffi_view_detach(view), EXPLORERKIT_FFI_OK);
  Check(@"viewport while detached", explorerkit_ffi_view_update_viewport(view, viewport) == EXPLORERKIT_FFI_RUNTIME_ERROR, LastError());
  ExpectStatus(@"reattach", explorerkit_ffi_view_attach(view, parent, viewport), EXPLORERKIT_FFI_OK);
  if (Load(view, @"/smoke/index.html")) {
    Pass(@"reattach");
  }

  // Runtime destroy detaches every view and stales every handle.
  ExplorerKitFFIRuntime runtime = gRuntime;
  ExpectStatus(@"destroy runtime", explorerkit_ffi_runtime_destroy(runtime), EXPLORERKIT_FFI_OK);
  Check(@"runtime destroy detaches", root.subviews.count == 0, [NSString stringWithFormat:@"%@", root.subviews]);
  Check(@"view stale after runtime destroy", explorerkit_ffi_view_detach(view) == EXPLORERKIT_FFI_STALE_HANDLE, LastError());
  uint8_t *bytes = nullptr;
  size_t length = 7;
  Check(@"runtime stale", explorerkit_ffi_runtime_update(runtime, &bytes, &length) == EXPLORERKIT_FFI_STALE_HANDLE && bytes == nullptr && length == 0, LastError());
  gRuntime = 0;
  Pass(@"shutdown");
}

@interface ExplorerKitFFIProofSceneDelegate : UIResponder <UIWindowSceneDelegate>
@property(nonatomic, strong) UIWindow *window;
@end

@implementation ExplorerKitFFIProofSceneDelegate
- (void)scene:(UIScene *)scene willConnectToSession:(UISceneSession *)session options:(UISceneConnectionOptions *)options
{
  self.window = [[UIWindow alloc] initWithWindowScene:(UIWindowScene *)scene];
  self.window.rootViewController = [UIViewController new];
  [self.window makeKeyAndVisible];
  // A run loop source, not a main-queue block: the scenario spins the run loop, and blocks
  // the host queues on the main queue must run meanwhile.
  [self performSelector:@selector(runScenario) withObject:nil afterDelay:0];
}

- (void)runScenario
{
  {
    gEvents = [NSMutableArray array];
    gRequests = [NSMutableArray array];
    @autoreleasepool {
      Scenario(self.window.rootViewController.view);
    }
    printf("EXPLORERKIT_IOS_FFI wakes %d (off main %d) on iOS %s\n", gWakes.load(), gWakesOffMain.load(), UIDevice.currentDevice.systemVersion.UTF8String);
    printf(gFailures == 0 ? "EXPLORERKIT_IOS_FFI_PROOF PASS\n" : "EXPLORERKIT_IOS_FFI_PROOF FAIL (%d failed)\n", gFailures);
    fflush(stdout);
    exit(gFailures == 0 ? 0 : 1);
  }
}
@end

@interface ExplorerKitFFIProofAppDelegate : UIResponder <UIApplicationDelegate>
@end

@implementation ExplorerKitFFIProofAppDelegate
@end

int main(int argc, char *argv[])
{
  @autoreleasepool {
    return UIApplicationMain(argc, argv, nil, NSStringFromClass(ExplorerKitFFIProofAppDelegate.class));
  }
}
