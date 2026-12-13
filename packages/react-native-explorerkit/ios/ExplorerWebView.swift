import ExplorerKitFFI
import UIKit

// The iOS adapter's engine side. It drives system WebKit views through the
// ExplorerKitFFI boundary; ExplorerView.mm stays the Fabric shell and turns
// the events this file hands it into React Native events. Nothing here is
// public: the class is reached from ExplorerView.mm by its Objective-C name.

private let ok = ExplorerKitFFIStatus(EXPLORERKIT_FFI_OK)
private let staleHandle = ExplorerKitFFIStatus(EXPLORERKIT_FFI_STALE_HANDLE)
private let wrongThread = ExplorerKitFFIStatus(EXPLORERKIT_FFI_WRONG_THREAD)
private let busy = ExplorerKitFFIStatus(EXPLORERKIT_FFI_BUSY)
private let viewFailed = ExplorerKitFFIStatus(EXPLORERKIT_FFI_VIEW_FAILED)
private let runtimeError = ExplorerKitFFIStatus(EXPLORERKIT_FFI_RUNTIME_ERROR)
private let panic = ExplorerKitFFIStatus(EXPLORERKIT_FFI_PANIC)

/// Holds the runtime weakly for the wake callback, which may run on any thread.
private final class WakeContext {
  weak var runtime: ExplorerKitRuntime?
}

/// The process's one ExplorerKitFFI runtime. It routes each view's events to
/// its ExplorerWebView and lives as long as the app.
final class ExplorerKitRuntime {
  static let shared = ExplorerKitRuntime()

  private var runtime: ExplorerKitFFIRuntime = 0
  private var wakeContext: Unmanaged<WakeContext>?
  private let views = NSMapTable<NSNumber, ExplorerWebView>.strongToWeakObjects()
  private var isPumping = false
  /// Answers decided during a pump; calls do not nest, so they go after it.
  private var deferredCommands: [(ExplorerKitFFIView, String)] = []

  private func createRuntimeIfNeeded() -> Bool {
    if runtime != 0 {
      return true
    }
    let context = WakeContext()
    context.runtime = self
    let retained = Unmanaged.passRetained(context)
    var created: ExplorerKitFFIRuntime = 0
    // A NULL store_id keeps WebKit's default store, so the cookies and sign-ins
    // of any WKWebView the app used before stay with its users.
    let status = explorerkit_ffi_runtime_create(
      { context, runtime in
        guard let context else { return }
        let wake = Unmanaged<WakeContext>.fromOpaque(context).takeUnretainedValue()
        DispatchQueue.main.async { wake.runtime?.pump(runtime) }
      },
      retained.toOpaque(),
      nil,
      &created
    )
    guard status == ok else {
      retained.release()
      return false
    }
    runtime = created
    wakeContext = retained
    return true
  }

  func createView(for view: ExplorerWebView) -> ExplorerKitFFIView {
    // The second try covers a runtime that a panic retired since the last call.
    for _ in 0..<2 {
      guard createRuntimeIfNeeded() else { return 0 }
      var handle: ExplorerKitFFIView = 0
      let status = explorerkit_ffi_view_create(
        runtime, ExplorerKitFFIEngine(EXPLORERKIT_FFI_ENGINE_SYSTEM_WEBVIEW), &handle)
      if status == ok {
        views.setObject(view, forKey: NSNumber(value: handle))
        return handle
      }
      guard status == staleHandle || status == panic else { return 0 }
      retire()
    }
    return 0
  }

  /// Destroys a view handle, retrying on the main queue while the boundary is
  /// busy. A view that stays mounted keeps receiving the handle's teardown
  /// receipts, such as simpleDialogDismissed, from the next update.
  func destroyView(_ handle: ExplorerKitFFIView, keepReceipts: Bool = false) {
    guard handle != 0 else { return }
    if !keepReceipts {
      views.removeObject(forKey: NSNumber(value: handle))
    }
    let status = explorerkit_ffi_view_destroy(handle)
    if status == wrongThread || status == busy {
      DispatchQueue.main.async { self.destroyView(handle, keepReceipts: keepReceipts) }
    }
  }

  /// A panic retired the runtime and every handle on it. Each view drops its
  /// handle and gets a new one on a new runtime the next time it needs one.
  func retire() {
    if runtime != 0 {
      _ = explorerkit_ffi_runtime_destroy(runtime)
      runtime = 0
    }
    wakeContext?.release()
    wakeContext = nil
    deferredCommands.removeAll()
    let retired = views.objectEnumerator()?.allObjects as? [ExplorerWebView] ?? []
    views.removeAllObjects()
    retired.forEach { $0.runtimeRetired() }
  }

  /// Sends a command once the running pump ends.
  func dispatchAfterPump(_ view: ExplorerKitFFIView, _ command: String) {
    deferredCommands.append((view, command))
  }

  private func pump(_ woken: ExplorerKitFFIRuntime) {
    if woken == runtime {
      pump()
    }
  }

  func pump() {
    guard runtime != 0, !isPumping else { return }
    isPumping = true
    var bytes: UnsafeMutablePointer<UInt8>?
    var length = 0
    let status = explorerkit_ffi_runtime_update(runtime, &bytes, &length)
    var events: [[String: Any]] = []
    if let bytes {
      let data = Data(bytes: bytes, count: length)
      explorerkit_ffi_bytes_free(bytes, length)
      events = (try? JSONSerialization.jsonObject(with: data)) as? [[String: Any]] ?? []
    }
    for tagged in events {
      // Receipts for a released view find no ExplorerWebView and are dropped.
      guard let handle = tagged["view"] as? NSNumber,
        let event = tagged["event"] as? [String: Any],
        let name = event["name"] as? String
      else { continue }
      views.object(forKey: handle)?.receive(name, event["payload"] as? [String: Any] ?? [:])
    }
    isPumping = false
    if status == staleHandle || status == panic {
      retire()
      return
    }
    let commands = deferredCommands
    deferredCommands.removeAll()
    for (handle, command) in commands {
      views.object(forKey: NSNumber(value: handle))?.dispatch(command)
    }
  }
}

@objc(EKExplorerWebView)
final class ExplorerWebView: UIView {
  /// The `url` prop. A change loads it, unless the page is already there: an
  /// app that mirrors onUrlChanged into the prop must not reload each page.
  @objc var url = "" {
    didSet { syncSurface() }
  }
  @objc var useReactNativeJavaScriptDialogs = false
  @objc var useReactNativeOnShouldStartLoadWithRequest = false
  /// Hands one boundary event to React Native and returns whether a listener
  /// took it.
  @objc var onEvent: ((String, [String: Any]) -> Bool)?

  private var view: ExplorerKitFFIView = 0
  private var attached = false
  private var closed = false
  private var loadedURL: String?
  /// The page's URL from the last urlChanged.
  private var pageURL: String?
  private var viewport = ExplorerKitFFIViewport()

  override init(frame: CGRect) {
    super.init(frame: frame)
    backgroundColor = .clear
  }

  required init?(coder: NSCoder) {
    fatalError("init(coder:) is not supported")
  }

  deinit {
    // The boundary retains this view while attached, so it is detached here.
    let handle = view
    if handle != 0 {
      DispatchQueue.main.async { ExplorerKitRuntime.shared.destroyView(handle) }
    }
  }

  override func didMoveToWindow() {
    super.didMoveToWindow()
    syncSurface()
  }

  override func layoutSubviews() {
    super.layoutSubviews()
    syncSurface()
  }

  @objc func sendControllerCommand(_ commandJson: String) {
    guard dispatch(commandJson) != ok,
      let data = commandJson.data(using: .utf8),
      let command = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
      let evaluationId = command["evaluationId"] as? String
    else { return }
    // The boundary sends no result for a command it refused, such as an
    // evaluation on a closed page; settle the JavaScript promise here.
    _ = onEvent?(
      "javascriptEvaluationResult",
      ["evaluationId": evaluationId, "ok": false, "errorType": "InternalError"])
  }

  /// Fabric reuses this view for another mount: the next one starts on a new
  /// page. Destroying the handle ends its pending prompts with WebKit's default.
  @objc func prepareForRecycle() {
    releaseView()
    closed = false
  }

  fileprivate func runtimeRetired() {
    view = 0
    attached = false
    loadedURL = nil
    pageURL = nil
  }

  private func createViewIfNeeded() -> Bool {
    if view == 0 {
      view = ExplorerKitRuntime.shared.createView(for: self)
    }
    return view != 0
  }

  private func releaseView(keepReceipts: Bool = false) {
    if attached {
      _ = explorerkit_ffi_view_detach(view)
    }
    ExplorerKitRuntime.shared.destroyView(view, keepReceipts: keepReceipts)
    runtimeRetired()
  }

  private func handleFailure(_ status: ExplorerKitFFIStatus) {
    if status == panic {
      ExplorerKitRuntime.shared.retire()
    } else {
      // One view's failure resets only that view; the next sync creates it again.
      releaseView(keepReceipts: true)
    }
  }

  private func currentViewport() -> ExplorerKitFFIViewport {
    let scale = window?.screen.scale ?? traitCollection.displayScale
    var viewport = ExplorerKitFFIViewport()
    viewport.width = UInt32(clamping: Int((max(0, bounds.width) * scale).rounded()))
    viewport.height = UInt32(clamping: Int((max(0, bounds.height) * scale).rounded()))
    viewport.scale_factor = Float(scale > 0 ? scale : 1)
    return viewport
  }

  private func syncSurface() {
    let next = currentViewport()
    guard window != nil, next.width > 0, next.height > 0, !closed else {
      detachSurface()
      return
    }
    guard createViewIfNeeded() else { return }

    if !attached {
      // The first queued load becomes the page's initial load.
      loadURLIfNeeded()
      guard view != 0 else { return }
      let status = explorerkit_ffi_view_attach(
        view, Unmanaged.passUnretained(self).toOpaque(), next)
      if status == ok {
        attached = true
        viewport = next
        ExplorerKitRuntime.shared.pump()
      } else {
        resetAfterSurfaceStatus(status)
      }
      return
    }

    loadURLIfNeeded()
    if viewport.width == next.width && viewport.height == next.height
      && viewport.scale_factor == next.scale_factor
    {
      return
    }
    let status = explorerkit_ffi_view_update_viewport(view, next)
    if status == ok {
      viewport = next
      ExplorerKitRuntime.shared.pump()
    } else {
      resetAfterSurfaceStatus(status)
    }
  }

  private func detachSurface() {
    guard view != 0, attached else { return }
    let status = explorerkit_ffi_view_detach(view)
    if status == ok {
      attached = false
    } else if status == busy {
      DispatchQueue.main.async { self.syncSurface() }
    } else {
      resetAfterSurfaceStatus(status)
    }
  }

  private func resetAfterSurfaceStatus(_ status: ExplorerKitFFIStatus) {
    if status == viewFailed || status == runtimeError || status == staleHandle || status == panic {
      handleFailure(status)
    }
  }

  private func loadURLIfNeeded() {
    guard !url.isEmpty, loadedURL != url else { return }
    if url == pageURL {
      loadedURL = url
      return
    }
    guard
      let data = try? JSONSerialization.data(withJSONObject: [
        "version": 1, "command": "loadUrl", "url": url,
      ]),
      let command = String(data: data, encoding: .utf8)
    else { return }
    if dispatch(command) == ok {
      loadedURL = url
    }
  }

  /// Passes one ControllerCommand v1 envelope to the boundary unchanged.
  @discardableResult
  fileprivate func dispatch(_ commandJson: String) -> ExplorerKitFFIStatus {
    if closed {
      // A page that closed itself stays blank, new URLs included.
      return staleHandle
    }
    guard createViewIfNeeded() else { return runtimeError }
    let bytes = Array(commandJson.utf8)
    guard !bytes.isEmpty else { return ExplorerKitFFIStatus(EXPLORERKIT_FFI_INVALID_ARGUMENT) }
    let status = bytes.withUnsafeBufferPointer {
      explorerkit_ffi_view_dispatch_command(view, $0.baseAddress, $0.count)
    }
    if status == ok {
      ExplorerKitRuntime.shared.pump()
    } else if status == staleHandle || status == panic {
      handleFailure(status)
    }
    return status
  }

  fileprivate func receive(_ name: String, _ payload: [String: Any]) {
    if name == "urlChanged" {
      pageURL = payload["url"] as? String
    }
    if name == "closed" {
      // A closed event retired the handle.
      closed = true
      view = 0
      attached = false
    }
    switch name {
    case "navigationRequested":
      guard let navigationId = payload["navigationId"] as? String else { return }
      if !(useReactNativeOnShouldStartLoadWithRequest && onEvent?(name, payload) == true) {
        // Nobody in React Native decides: WebKit's default, allow.
        answer(["command": "resolveNavigationRequest", "navigationId": navigationId, "allow": true])
      }
    case "simpleDialogRequested":
      guard let dialogId = payload["dialogId"] as? String else { return }
      if !(useReactNativeJavaScriptDialogs && onEvent?(name, payload) == true) {
        // WebKit's default: an alert completes; confirm is false and prompt null.
        answer([
          "command": "resolveSimpleDialog", "dialogId": dialogId,
          "confirmed": payload["kind"] as? String == "alert", "promptValue": NSNull(),
        ])
      }
    default:
      _ = onEvent?(name, payload)
    }
  }

  private func answer(_ command: [String: Any]) {
    var envelope = command
    envelope["version"] = 1
    guard let data = try? JSONSerialization.data(withJSONObject: envelope),
      let json = String(data: data, encoding: .utf8)
    else { return }
    ExplorerKitRuntime.shared.dispatchAfterPump(view, json)
  }
}
