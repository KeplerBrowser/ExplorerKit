package com.kepler.explorerkit.androidexample

import android.content.Context
import android.util.AttributeSet
import android.util.Log
import com.kepler.explorerkit.androidhost.ExplorerHostEvent
import com.kepler.explorerkit.androidhost.ExplorerHostView
import com.kepler.explorerkit.androidhost.ExplorerInputPickerDialogs

/**
 * Native Android view used by the proof app to host Servo without React Native.
 *
 * The shared `ExplorerHostView` in `crates/explorerkit-host-android/android` owns the surface,
 * frame updates, touch, and text input. This view adds only what the proof app needs on top: event
 * logging, the event callback, the shared picker dialogs, and prompt answers for the UI in
 * `MainActivity`.
 */
class NativeExplorerView : ExplorerHostView {
  var onHostEvent: ((NativeHostEvent) -> Unit)? = null

  private val inputPickerDialogs =
    ExplorerInputPickerDialogs(
      view = this,
      dialogContext = { context },
      isRequestActive = { inputMethodId -> isInputMethodActive(inputMethodId) },
      commitValue = { value -> commitInputMethodValue(value) },
      dismissInputMethod = { dismissInputMethod() }
    )

  override val triggersContextMenuOnSecondaryButton: Boolean
    get() = true

  constructor(context: Context) : super(context)
  constructor(context: Context, attrs: AttributeSet?) : super(context, attrs)
  constructor(context: Context, attrs: AttributeSet?, defStyleAttr: Int) : super(
    context,
    attrs,
    defStyleAttr
  )

  fun resolveNavigationRequest(navigationId: String, allow: Boolean) {
    dispatchBrowserCommand { binding.resolveNavigationRequest(navigationId, allow) }
  }

  fun resolveSimpleDialog(dialogId: String, action: Int, promptValue: String?) {
    dispatchBrowserCommand { binding.resolveSimpleDialog(dialogId, action, promptValue) }
  }

  fun resolveSelectElement(selectElementId: String, selectedOptions: IntArray) {
    dispatchBrowserCommand { binding.resolveSelectElement(selectElementId, selectedOptions) }
  }

  fun resolveContextMenu(contextMenuId: String, action: String) {
    dispatchBrowserCommand { binding.resolveContextMenu(contextMenuId, action) }
  }

  fun dismissContextMenu(contextMenuId: String) {
    dispatchBrowserCommand { binding.dismissContextMenu(contextMenuId) }
  }

  fun resolveFilePicker(filePickerId: String, selectedPaths: Array<String>) {
    dispatchBrowserCommand { binding.resolveFilePicker(filePickerId, selectedPaths) }
  }

  fun dismissFilePicker(filePickerId: String) {
    dispatchBrowserCommand { binding.dismissFilePicker(filePickerId) }
  }

  fun hasPendingPermissionRequest(): Boolean = !isDisposed && binding.hasPendingPermissionRequest()

  fun getPendingPermissionRequest(): NativePermissionRequest? {
    if (isDisposed) {
      return null
    }

    return binding.getPendingPermissionRequest()?.let { request ->
      NativePermissionRequest(
        permission = request.permission,
        origin = request.origin
      )
    }
  }

  fun resolvePermission(allow: Boolean) {
    dispatchBrowserCommand { binding.resolvePermission(allow) }
  }

  fun dismissInputMethodIfActive(): Boolean {
    if (isDisposed || !hasActiveInputMethod) {
      return false
    }

    dismissInputMethod()
    return true
  }

  override fun showInputPicker(event: ExplorerHostEvent.InputMethodRequested) {
    inputPickerDialogs.show(event)
  }

  override fun dismissInputPicker() {
    inputPickerDialogs.dismiss()
  }

  override fun onHostEvent(event: ExplorerHostEvent) {
    val nativeEvent = NativeHostEvent.from(event)
    Log.i(TAG, "ExplorerKit event: ${nativeEvent.describe()}")
    onHostEvent?.invoke(nativeEvent)
  }

  private fun dispatchBrowserCommand(command: () -> List<ExplorerHostEvent>) {
    if (isDisposed) {
      return
    }

    dispatchHostEvents(command())
    scheduleFrameCallback()
  }

  companion object {
    private const val TAG = "NativeExplorerView"
  }
}
