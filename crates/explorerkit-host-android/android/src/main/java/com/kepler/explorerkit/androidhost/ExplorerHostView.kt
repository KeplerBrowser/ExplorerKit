package com.kepler.explorerkit.androidhost

import android.content.Context
import android.graphics.Rect
import android.text.Editable
import android.text.InputType
import android.text.Selection
import android.text.SpannableStringBuilder
import android.util.AttributeSet
import android.view.Choreographer
import android.view.GestureDetector
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.inputmethod.BaseInputConnection
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputConnection
import android.view.inputmethod.InputMethodManager
import android.widget.FrameLayout

/**
 * Proof-only Android view core shared by repo-local consumers.
 *
 * This view owns the work every Android host needs and that Android only offers through a `View`:
 * the `SurfaceView` and its lifecycle, the `Choreographer` frame loop, touch and context-click
 * translation, and the text input connection. It also shrinks the page viewport under the on-screen
 * keyboard when a subclass reports the keyboard height through [applyImeBottomInset]. It shows no
 * UI of its own. React Native Android and the Kotlin Android
 * examples subclass it and add their own event delivery and prompt UI, including pickers.
 *
 * Rust stays the owner of browser state. This view only carries input in and events out through
 * [ExplorerViewBinding]. It is intentionally not a stable public Kotlin SDK or AAR API.
 */
open class ExplorerHostView : FrameLayout {
  /** The shared binding. Subclasses use it for prompt answers that this view does not own. */
  protected val binding = ExplorerViewBinding(context.applicationContext)

  private val viewportInsetsController = ExplorerViewportInsetsController()
  private val surfaceLifecycleCoordinator = ExplorerSurfaceLifecycleCoordinator(
    onSurfaceAttached = { surface, width, height ->
      viewportInsetsController.onSurfaceAttached(width, height)?.let { viewport ->
        dispatchHostEvents(
          binding.attachSurface(surface, viewport.width, viewport.height, currentDensity())
        )
      }
    },
    onSurfaceResized = { width, height ->
      viewportInsetsController.onSurfaceResized(width, height)?.let { viewport ->
        dispatchHostEvents(binding.resizeSurface(viewport.width, viewport.height, currentDensity()))
      }
    },
    onSurfaceDetached = {
      viewportInsetsController.onSurfaceDetached()
      dispatchHostEvents(binding.detachSurface())
    },
    onLoadUrl = { url ->
      dispatchHostEvents(binding.loadUrl(url))
      scheduleFrameCallback()
    },
    onRenderingStarted = ::startFrameLoop,
    onRenderingStopped = ::stopFrameLoop
  )
  private val frameCallback =
    object : Choreographer.FrameCallback {
      override fun doFrame(frameTimeNanos: Long) {
        frameCallbackPosted = false
        if (isDisposed || !isFrameLoopActive) {
          return
        }

        dispatchHostEvents(binding.performUpdates())
        scheduleFrameCallback()
      }
    }
  private val gestureDetector =
    GestureDetector(
      context,
      object : GestureDetector.SimpleOnGestureListener() {
        override fun onDown(e: MotionEvent): Boolean = true

        override fun onLongPress(e: MotionEvent) {
          triggerContextMenu(e)
        }
      }
    )
  private val surfaceCallback =
    object : SurfaceHolder.Callback {
      override fun surfaceCreated(holder: SurfaceHolder) {
        val surfaceFrame = holder.surfaceFrame
        surfaceLifecycleCoordinator.onSurfaceCreated(
          holder.surface,
          surfaceFrame.width(),
          surfaceFrame.height()
        )
      }

      override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        surfaceLifecycleCoordinator.onSurfaceResized(width, height)
      }

      override fun surfaceDestroyed(holder: SurfaceHolder) {
        surfaceLifecycleCoordinator.onSurfaceDestroyed()
      }
    }
  private val surfaceView: SurfaceView
  private val imeEditable = SpannableStringBuilder()
  private var frameCallbackPosted = false
  private var activeInputMethod: ExplorerHostEvent.InputMethodRequested? = null
  private var contextMenuPointerId: Int? = null
  private var backendHasFocus = false

  /** True once [dispose] has run. A disposed view sends nothing more to the host. */
  protected var isDisposed = false
    private set

  /** True while a surface is attached and the frame loop is allowed to run. */
  protected var isFrameLoopActive = false
    private set

  /** True while the page has an input method request open, for text or for a picker. */
  protected val hasActiveInputMethod: Boolean
    get() = activeInputMethod != null

  /** True while the open input method request is the one with this id and the view is alive. */
  protected fun isInputMethodActive(inputMethodId: String): Boolean =
    !isDisposed && activeInputMethod?.inputMethodId == inputMethodId

  init {
    isFocusable = true
    isFocusableInTouchMode = true
    surfaceView = SurfaceView(context)
    surfaceView.holder.addCallback(surfaceCallback)
    surfaceView.isClickable = true
    surfaceView.isFocusable = false
    surfaceView.isFocusableInTouchMode = false
    surfaceView.setOnTouchListener { _, event -> handleTouchEvent(event) }
    surfaceView.setOnGenericMotionListener { _, event -> handleGenericMotionEvent(event) }
    addView(surfaceView, LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.MATCH_PARENT))
  }

  constructor(context: Context) : super(context)
  constructor(context: Context, attrs: AttributeSet?) : super(context, attrs)
  constructor(context: Context, attrs: AttributeSet?, defStyleAttr: Int) : super(
    context,
    attrs,
    defStyleAttr
  )

  fun loadUrl(url: String) {
    surfaceLifecycleCoordinator.loadUrl(url)
  }

  fun reload() {
    dispatchHostEvents(binding.reload())
    scheduleFrameCallback()
  }

  fun goBack() {
    dispatchHostEvents(binding.goBack())
    scheduleFrameCallback()
  }

  fun goForward() {
    dispatchHostEvents(binding.goForward())
    scheduleFrameCallback()
  }

  fun focus() {
    requestFocus()
    syncBackendFocusState(true)
  }

  fun blur() {
    clearFocus()
    syncBackendFocusState(false)
  }

  /**
   * Ends the view. Idempotent. Subclasses release their own prompt UI in [onDispose], which runs
   * first while the binding still accepts answers.
   */
  fun dispose() {
    if (isDisposed) {
      return
    }

    onDispose()
    dismissInputPicker()
    if (activeInputMethod != null) {
      binding.dismissInputMethod()
      clearActiveInputMethodUi()
    }
    isDisposed = true
    onDisposed()
    surfaceView.holder.removeCallback(surfaceCallback)
    surfaceLifecycleCoordinator.onViewDisposed()
    binding.dispose()
  }

  /**
   * Whether a secondary mouse button press asks the page for a context menu, as a long press
   * does. Off by default. The Kotlin example turns it on; it is not yet verified for other hosts.
   */
  protected open val triggersContextMenuOnSecondaryButton: Boolean
    get() = false

  /** Called at the start of [dispose], before the binding is disposed. */
  protected open fun onDispose() = Unit

  /** Called during [dispose], once [isDisposed] is true and before the surface is released. */
  protected open fun onDisposed() = Unit

  /**
   * Delivers one event from the host. The view has already applied the events it owns (input
   * method requests). Subclasses forward the event to their app and show their prompt UI.
   */
  protected open fun onHostEvent(event: ExplorerHostEvent) = Unit

  /** Called whenever [hasActiveInputMethod] may have changed. */
  protected open fun onInputMethodStateChanged() = Unit

  /**
   * The page opened a date, time, color, month or week input. This view shows no UI of its own:
   * subclasses show a picker here, answer with [commitInputMethodValue], then call
   * [dismissInputMethod]. Called again for a request that is already open when its state changes.
   */
  protected open fun showInputPicker(event: ExplorerHostEvent.InputMethodRequested) = Unit

  /** Subclasses close the picker they opened in [showInputPicker], if any, without answering. */
  protected open fun dismissInputPicker() = Unit

  /** Hands a batch of host events to this view and then to [onHostEvent], in order. */
  protected open fun dispatchHostEvents(events: List<ExplorerHostEvent>) {
    for (event in events) {
      when (event) {
        is ExplorerHostEvent.InputMethodRequested -> handleInputMethodRequested(event)
        is ExplorerHostEvent.InputMethodDismissed -> handleInputMethodDismissed(event)
        else -> Unit
      }
      onHostEvent(event)
    }
  }

  /** Asks for one frame. Does nothing while no surface is attached or after [dispose]. */
  protected fun scheduleFrameCallback() {
    if (isDisposed || !isFrameLoopActive || frameCallbackPosted) {
      return
    }

    frameCallbackPosted = true
    Choreographer.getInstance().postFrameCallback(frameCallback)
  }

  /**
   * Reports the height the on-screen keyboard covers at the bottom of the window, in pixels, and
   * shrinks the page viewport to the part that stays visible.
   */
  protected fun applyImeBottomInset(imeBottomInset: Int) {
    viewportInsetsController.onImeInsetChanged(imeBottomInset)?.let { viewport ->
      dispatchHostEvents(binding.resizeSurface(viewport.width, viewport.height, currentDensity()))
      scheduleFrameCallback()
    }
  }

  /** Closes the page's open input method request, as the back key does. */
  protected fun dismissInputMethod() {
    dispatchHostEvents(binding.dismissInputMethod())
    scheduleFrameCallback()
  }

  override fun onFocusChanged(gainFocus: Boolean, direction: Int, previouslyFocusedRect: Rect?) {
    super.onFocusChanged(gainFocus, direction, previouslyFocusedRect)
    syncBackendFocusState(gainFocus)
  }

  private fun handleTouchEvent(event: MotionEvent): Boolean {
    if (isDisposed) {
      return false
    }

    if (triggersContextMenuOnSecondaryButton && isSecondaryButtonContextClick(event)) {
      triggerContextMenu(event)
      return true
    }

    gestureDetector.onTouchEvent(event)

    when (event.actionMasked) {
      MotionEvent.ACTION_DOWN,
      MotionEvent.ACTION_POINTER_DOWN -> {
        if (event.actionMasked == MotionEvent.ACTION_DOWN) {
          contextMenuPointerId = null
          if (!isFocused) {
            requestFocus()
          }
        }
        dispatchTouchEvent(TOUCH_EVENT_DOWN, event.actionIndex, event)
      }
      MotionEvent.ACTION_MOVE -> {
        for (index in 0 until event.pointerCount) {
          if (event.getPointerId(index) == contextMenuPointerId) {
            continue
          }
          dispatchTouchEvent(TOUCH_EVENT_MOVE, index, event)
        }
      }
      MotionEvent.ACTION_UP,
      MotionEvent.ACTION_POINTER_UP -> {
        val pointerId = event.getPointerId(event.actionIndex)
        if (pointerId == contextMenuPointerId) {
          contextMenuPointerId = null
          return true
        }
        dispatchTouchEvent(TOUCH_EVENT_UP, event.actionIndex, event)
        if (event.actionMasked == MotionEvent.ACTION_UP) {
          performClick()
        }
      }
      MotionEvent.ACTION_CANCEL -> {
        for (index in 0 until event.pointerCount) {
          if (event.getPointerId(index) == contextMenuPointerId) {
            continue
          }
          dispatchTouchEvent(TOUCH_EVENT_CANCEL, index, event)
        }
        contextMenuPointerId = null
      }
      else -> return false
    }

    scheduleFrameCallback()
    return true
  }

  private fun handleGenericMotionEvent(event: MotionEvent): Boolean {
    if (isDisposed || !triggersContextMenuOnSecondaryButton) {
      return false
    }

    return when {
      isSecondaryButtonContextClick(event) -> {
        triggerContextMenu(event)
        true
      }
      event.actionMasked == MotionEvent.ACTION_BUTTON_RELEASE &&
        event.actionButton == MotionEvent.BUTTON_SECONDARY -> {
        contextMenuPointerId = null
        true
      }
      else -> false
    }
  }

  private fun isSecondaryButtonContextClick(event: MotionEvent): Boolean {
    val isButtonAction =
      event.actionMasked == MotionEvent.ACTION_BUTTON_PRESS || event.actionMasked == MotionEvent.ACTION_DOWN
    val secondaryButtonActive =
      event.actionButton == MotionEvent.BUTTON_SECONDARY ||
        (event.buttonState and MotionEvent.BUTTON_SECONDARY) == MotionEvent.BUTTON_SECONDARY
    return isButtonAction && secondaryButtonActive
  }

  private fun dispatchTouchEvent(action: Int, pointerIndex: Int, event: MotionEvent) {
    dispatchHostEvents(
      binding.dispatchTouchEvent(
        action,
        event.getPointerId(pointerIndex),
        event.getX(pointerIndex),
        event.getY(pointerIndex)
      )
    )
  }

  private fun triggerContextMenu(event: MotionEvent) {
    if (isDisposed || event.pointerCount != 1) {
      return
    }

    val pointerId = event.getPointerId(0)
    if (contextMenuPointerId == pointerId) {
      return
    }

    contextMenuPointerId = pointerId
    dispatchHostEvents(binding.dispatchTouchEvent(TOUCH_EVENT_CANCEL, pointerId, event.x, event.y))
    dispatchHostEvents(binding.triggerContextMenu(event.x, event.y))
    scheduleFrameCallback()
  }

  override fun performClick(): Boolean = super.performClick()

  override fun onCheckIsTextEditor(): Boolean {
    val inputMethod = activeInputMethod ?: return false
    return !ExplorerInputPickerValues.isPickerInputType(inputMethod.type)
  }

  override fun onCreateInputConnection(outAttrs: EditorInfo): InputConnection? {
    val inputMethod = activeInputMethod ?: return null
    if (ExplorerInputPickerValues.isPickerInputType(inputMethod.type)) {
      return null
    }
    outAttrs.inputType = editorInputType(inputMethod)
    outAttrs.imeOptions =
      if (inputMethod.multiline) {
        EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_ACTION_NONE
      } else {
        EditorInfo.IME_FLAG_NO_FULLSCREEN or EditorInfo.IME_ACTION_DONE
      }
    val selection = inputMethod.insertionPoint ?: inputMethod.text.length
    outAttrs.initialSelStart = selection
    outAttrs.initialSelEnd = selection

    return object : BaseInputConnection(this, true) {
      override fun getEditable(): Editable = imeEditable

      override fun commitText(text: CharSequence?, newCursorPosition: Int): Boolean {
        val committedText = text?.toString().orEmpty()
        val handled = super.commitText(text, newCursorPosition)
        dispatchImeComposition(IME_COMPOSITION_END, committedText)
        return handled
      }

      override fun setComposingText(text: CharSequence?, newCursorPosition: Int): Boolean {
        val composingText = text?.toString().orEmpty()
        val handled = super.setComposingText(text, newCursorPosition)
        dispatchImeComposition(IME_COMPOSITION_UPDATE, composingText)
        return handled
      }

      override fun deleteSurroundingText(beforeLength: Int, afterLength: Int): Boolean {
        val handled = super.deleteSurroundingText(beforeLength, afterLength)
        repeat(beforeLength.coerceAtLeast(0)) {
          dispatchKeyboardKey(KEYBOARD_KEY_BACKSPACE)
        }
        repeat(afterLength.coerceAtLeast(0)) {
          dispatchKeyboardKey(KEYBOARD_KEY_DELETE)
        }
        return handled
      }

      override fun sendKeyEvent(event: KeyEvent): Boolean {
        if (event.action != KeyEvent.ACTION_DOWN) {
          return super.sendKeyEvent(event)
        }

        when (event.keyCode) {
          KeyEvent.KEYCODE_DEL -> {
            dispatchKeyboardKey(KEYBOARD_KEY_BACKSPACE)
            return true
          }
          KeyEvent.KEYCODE_FORWARD_DEL -> {
            dispatchKeyboardKey(KEYBOARD_KEY_DELETE)
            return true
          }
          KeyEvent.KEYCODE_ENTER -> {
            dispatchKeyboardKey(KEYBOARD_KEY_ENTER)
            return true
          }
        }

        return super.sendKeyEvent(event)
      }

      override fun performEditorAction(actionCode: Int): Boolean {
        if (!inputMethod.multiline) {
          dispatchKeyboardKey(KEYBOARD_KEY_ENTER)
          return true
        }
        return super.performEditorAction(actionCode)
      }

      override fun setSelection(start: Int, end: Int): Boolean {
        Selection.setSelection(
          imeEditable,
          start.coerceIn(0, imeEditable.length),
          end.coerceIn(0, imeEditable.length)
        )
        return true
      }
    }
  }

  override fun onKeyPreIme(keyCode: Int, event: KeyEvent): Boolean {
    if (
      keyCode == KeyEvent.KEYCODE_BACK &&
      event.action == KeyEvent.ACTION_UP &&
      activeInputMethod != null
    ) {
      dismissInputMethod()
      // Consume hardware-back here because older Android versions can also dispatch the same
      // back action through OnBackPressedDispatcher while the IME is visible.
      return true
    }
    return super.onKeyPreIme(keyCode, event)
  }

  private fun currentDensity(): Float = resources.displayMetrics.density

  private fun handleInputMethodRequested(event: ExplorerHostEvent.InputMethodRequested) {
    activeInputMethod = event
    onInputMethodStateChanged()
    if (ExplorerInputPickerValues.isPickerInputType(event.type)) {
      if (!isFocused) {
        requestFocus()
      }
      inputMethodManager()?.hideSoftInputFromWindow(windowToken, 0)
      inputMethodManager()?.restartInput(this)
      showInputPicker(event)
      return
    }

    dismissInputPicker()
    syncEditableFromInputMethod(event)
    if (!isFocused) {
      requestFocus()
    }
    inputMethodManager()?.restartInput(this)
    if (event.allowVirtualKeyboard) {
      post {
        inputMethodManager()?.showSoftInput(this, InputMethodManager.SHOW_IMPLICIT)
        requestApplyInsets()
      }
    }
  }

  private fun handleInputMethodDismissed(event: ExplorerHostEvent.InputMethodDismissed) {
    if (activeInputMethod?.inputMethodId != event.inputMethodId) {
      return
    }

    clearActiveInputMethodUi()
    requestApplyInsets()
  }

  private fun syncEditableFromInputMethod(event: ExplorerHostEvent.InputMethodRequested) {
    imeEditable.replace(0, imeEditable.length, event.text)
    val selection = (event.insertionPoint ?: event.text.length).coerceIn(0, imeEditable.length)
    Selection.setSelection(imeEditable, selection)
  }

  private fun editorInputType(inputMethod: ExplorerHostEvent.InputMethodRequested): Int {
    var inputType =
      when (inputMethod.type) {
        "email" -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_EMAIL_ADDRESS
        "number" -> InputType.TYPE_CLASS_NUMBER
        "password" -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_PASSWORD
        "search" -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_WEB_EDIT_TEXT
        "tel" -> InputType.TYPE_CLASS_PHONE
        "text" -> InputType.TYPE_CLASS_TEXT
        "url" -> InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI
        else -> InputType.TYPE_CLASS_TEXT
      }
    if (inputMethod.multiline) {
      inputType = inputType or InputType.TYPE_TEXT_FLAG_MULTI_LINE
    }
    return inputType
  }

  private fun inputMethodManager(): InputMethodManager? =
    context.getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager

  private fun clearActiveInputMethodUi() {
    dismissInputPicker()
    activeInputMethod = null
    imeEditable.clear()
    inputMethodManager()?.hideSoftInputFromWindow(windowToken, 0)
    inputMethodManager()?.restartInput(this)
    onInputMethodStateChanged()
  }

  private fun syncBackendFocusState(focused: Boolean) {
    if (isDisposed || backendHasFocus == focused) {
      return
    }

    backendHasFocus = focused
    dispatchHostEvents(if (focused) binding.focus() else binding.blur())
    scheduleFrameCallback()
  }

  private fun dispatchImeComposition(state: Int, text: String) {
    dispatchHostEvents(binding.dispatchImeComposition(state, text))
    scheduleFrameCallback()
  }

  /** Sends a value picked for the open input method request to the page. */
  protected fun commitInputMethodValue(text: String) {
    dispatchImeComposition(IME_COMPOSITION_END, text)
  }

  private fun dispatchKeyboardKey(key: Int) {
    dispatchHostEvents(binding.dispatchKeyboardKey(key))
    scheduleFrameCallback()
  }

  private fun startFrameLoop() {
    isFrameLoopActive = true
    scheduleFrameCallback()
  }

  private fun stopFrameLoop() {
    isFrameLoopActive = false
    if (!frameCallbackPosted) {
      return
    }

    Choreographer.getInstance().removeFrameCallback(frameCallback)
    frameCallbackPosted = false
  }
}
