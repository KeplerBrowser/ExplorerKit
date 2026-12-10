package com.kepler.explorerkit.reactnative

import com.kepler.explorerkit.androidhost.ContextMenuElementInformation
import com.kepler.explorerkit.androidhost.ContextMenuItem
import com.kepler.explorerkit.androidhost.SIMPLE_DIALOG_ACTION_CONFIRM
import com.kepler.explorerkit.androidhost.SIMPLE_DIALOG_ACTION_DISMISS
import com.kepler.explorerkit.androidhost.SelectElementOption
import com.kepler.explorerkit.androidhost.SelectElementOptionOrOptgroup
import com.kepler.explorerkit.androidhost.ExplorerHostEvent
import com.kepler.explorerkit.androidhost.ExplorerHostView
import com.kepler.explorerkit.androidhost.ExplorerInputPickerDialogs

import android.app.AlertDialog
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.ContentResolver
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.Rect
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.provider.OpenableColumns
import android.util.AttributeSet
import android.view.View
import android.view.ViewGroup
import android.widget.ArrayAdapter
import android.widget.CheckBox
import android.widget.EditText
import android.widget.LinearLayout
import android.widget.RadioButton
import android.widget.ScrollView
import android.widget.TextView
import android.webkit.MimeTypeMap
import androidx.activity.OnBackPressedCallback
import androidx.activity.OnBackPressedDispatcherOwner
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import com.facebook.react.bridge.BaseActivityEventListener
import com.facebook.react.uimanager.ThemedReactContext
import com.facebook.react.uimanager.UIManagerHelper
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.util.Locale
import java.util.UUID
import kotlin.math.roundToInt

private const val FILE_PICKER_REQUEST_CODE = 0x5346
private const val STATUS_OK = 0
private const val STATUS_NULL_POINTER = 2
private const val STATUS_BACKEND_ERROR = 4
private const val STATUS_INVALID_CONTROLLER_HANDLE = 5
private const val STATUS_EXPIRED_CONTROLLER_HANDLE = 6

class ExplorerView : ExplorerHostView {
  private val mainHandler = Handler(Looper.getMainLooper())
  private val inputPickerDialogs =
    ExplorerInputPickerDialogs(
      view = this,
      dialogContext = { dialogHostContext() },
      isRequestActive = { inputMethodId -> isInputMethodActive(inputMethodId) },
      commitValue = { value -> commitInputMethodValue(value) },
      dismissInputMethod = { dismissInputMethod() }
    )
  private val activeDialogs = mutableMapOf<String, AlertDialog>()
  private val pendingReactNativeDialogs = mutableSetOf<String>()
  private val pendingReactNativeContextMenus =
    mutableMapOf<String, ExplorerHostEvent.ContextMenuRequested>()
  private var controllerReadyDispatched = false
  private var activeSelectElement: ExplorerHostEvent.SelectElementRequested? = null
  private var activeSelectElementDialog: AlertDialog? = null
  private var activeContextMenu: ExplorerHostEvent.ContextMenuRequested? = null
  private var activeContextMenuDialog: AlertDialog? = null
  private var activeFilePicker: ExplorerHostEvent.FilePickerRequested? = null
  private var activePermissionRequest: ExplorerHostEvent.PermissionRequested? = null
  private var activePermissionDialog: AlertDialog? = null
  private var filePickerListenerRegistered = false
  private val filePickerCacheRoot = File(context.cacheDir, "explorerkit-file-picker-${UUID.randomUUID()}")
  private val filePickerActivityListener: BaseActivityEventListener =
    object : BaseActivityEventListener() {
      override fun onActivityResult(
        activity: Activity,
        requestCode: Int,
        resultCode: Int,
        data: Intent?
      ) {
        if (requestCode != FILE_PICKER_REQUEST_CODE || isDisposed) {
          return
        }
        handleFilePickerResult(resultCode, data)
      }
    }
  private val backPressedCallback =
    object : OnBackPressedCallback(false) {
      override fun handleOnBackPressed() {
        when {
          hasActiveInputMethod -> dismissInputMethod()
          canGoBackInHost && isFocused -> goBack()
          else -> {
            isEnabled = false
            registeredBackPressedDispatcherOwner?.onBackPressedDispatcher?.onBackPressed()
            updateBackPressedCallback()
          }
        }
      }
    }

  var currentUrl: String? = null
    private set

  var useReactNativeJavaScriptDialogs: Boolean = false

  var useReactNativeContextMenus: Boolean = false
  var useReactNativeOnShouldStartLoadWithRequest: Boolean = false
  private var canGoBackInHost = false
  private var registeredBackPressedDispatcherOwner: OnBackPressedDispatcherOwner? = null

  init {
    ViewCompat.setOnApplyWindowInsetsListener(this) { _, insets ->
      handleWindowInsets(insets)
      insets
    }
  }

  constructor(context: Context) : super(context)
  constructor(context: Context, attrs: AttributeSet?) : super(context, attrs)
  constructor(context: Context, attrs: AttributeSet?, defStyleAttr: Int) : super(
    context,
    attrs,
    defStyleAttr
  )

  fun sendControllerCommand(commandJson: String) {
    val evaluationId = evaluationIdForJavaScriptEvaluationCommand(commandJson)
    if (evaluationId != null && !isJavaScriptEvaluationDispatchReady()) {
      dispatchHostEvents(
        listOf(
          ExplorerHostEvent.JavaScriptEvaluationResult(
            evaluationId = evaluationId,
            ok = false,
            valueJson = null,
            errorType = "WebViewNotReady"
          )
        )
      )
      return
    }

    val status = binding.sendControllerCommand(commandJson)
    if (status != STATUS_OK) {
      if (evaluationId != null) {
        dispatchHostEvents(
          listOf(
            ExplorerHostEvent.JavaScriptEvaluationResult(
              evaluationId = evaluationId,
              ok = false,
              valueJson = null,
              errorType = javascriptEvaluationErrorTypeForControllerStatus(status)
            )
          )
        )
      }
      return
    }

    scheduleFrameCallback()
  }

  override fun onDispose() {
    resolveAndDismissAllDialogs()
    dismissActiveSelectElementDialog()
    dismissActiveContextMenuDialog()
    denyPendingPermissionRequest()
    dismissActivePermissionDialog()
    clearActiveFilePicker()
    unregisterFilePickerActivityListener()
    filePickerCacheRoot.deleteRecursively()
    pendingReactNativeContextMenus.clear()
    activeSelectElement = null
    activeContextMenu = null
    activePermissionRequest = null
  }

  override fun onDisposed() {
    unregisterBackPressedCallback()
  }

  override fun onAttachedToWindow() {
    super.onAttachedToWindow()
    registerBackPressedCallback()
    registerFilePickerActivityListener()
    dispatchControllerReady()
    updateBackPressedCallback()
    ViewCompat.requestApplyInsets(this)
  }

  override fun onDetachedFromWindow() {
    unregisterBackPressedCallback()
    super.onDetachedFromWindow()
  }

  override fun onFocusChanged(gainFocus: Boolean, direction: Int, previouslyFocusedRect: Rect?) {
    super.onFocusChanged(gainFocus, direction, previouslyFocusedRect)
    updateBackPressedCallback()
  }

  override fun dispatchHostEvents(events: List<ExplorerHostEvent>) {
    val reactContext = context as? ThemedReactContext
    val eventDispatcher = reactContext?.let(UIManagerHelper::getEventDispatcher)
    val surfaceId = reactContext?.let(UIManagerHelper::getSurfaceId)
    if (eventDispatcher != null && surfaceId != null) {
      dispatchControllerReady(eventDispatcher, surfaceId)
    }

    super.dispatchHostEvents(events)
  }

  override fun onHostEvent(event: ExplorerHostEvent) {
    val reactContext = context as? ThemedReactContext
    val eventDispatcher = reactContext?.let(UIManagerHelper::getEventDispatcher)
    val surfaceId = reactContext?.let(UIManagerHelper::getSurfaceId)

    when (event) {
      is ExplorerHostEvent.NavigationRequested ->
        if (useReactNativeOnShouldStartLoadWithRequest && eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(
            ExplorerShouldStartLoadWithRequestRequestedEvent(
              surfaceId = surfaceId,
              viewId = id,
              navigationId = event.navigationId,
              url = event.url
            )
          )
        } else {
          sendControllerCommand(resolveNavigationRequestCommandJson(event.navigationId, true))
        }
      is ExplorerHostEvent.PopupRequested ->
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(
            ExplorerCreateNewWebViewRequestedEvent(
              surfaceId = surfaceId,
              viewId = id,
              payload = createNewWebViewRequestedEventPayload(event)
            )
          )
        }
      is ExplorerHostEvent.PopupCreated,
      is ExplorerHostEvent.PopupCreationFailed -> Unit
      is ExplorerHostEvent.UrlChanged -> {
        currentUrl = event.url
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(ExplorerUrlChangedEvent(surfaceId, id, event.url))
        }
      }
      is ExplorerHostEvent.PageTitleChanged ->
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(ExplorerPageTitleChangedEvent(surfaceId, id, event.title))
        }
      is ExplorerHostEvent.StatusTextChanged ->
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(ExplorerStatusTextChangedEvent(surfaceId, id, event.status))
        }
      is ExplorerHostEvent.LoadStatusChanged -> {
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(
            ExplorerLoadStatusChangedEvent(surfaceId, id, event.status)
          )
        }
      }
      is ExplorerHostEvent.HistoryChanged -> {
        canGoBackInHost = event.canGoBack
        updateBackPressedCallback()
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(
            ExplorerHistoryChangedEvent(
              surfaceId = surfaceId,
              viewId = id,
              entries = event.entries,
              current = event.current,
              canGoBack = event.canGoBack,
              canGoForward = event.canGoForward
            )
          )
        }
      }
      is ExplorerHostEvent.FocusChanged ->
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(ExplorerFocusChangedEvent(surfaceId, id, event.isFocused))
        }
      is ExplorerHostEvent.CursorChanged ->
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(ExplorerCursorChangedEvent(surfaceId, id, event.cursor))
        }
      is ExplorerHostEvent.FullscreenChanged ->
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(
            ExplorerFullscreenChangedEvent(surfaceId, id, event.isFullscreen)
          )
        }
      ExplorerHostEvent.Closed ->
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(ExplorerClosedEvent(surfaceId, id))
        }
      is ExplorerHostEvent.Crashed -> {
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(
            ExplorerCrashedEvent(surfaceId, id, event.reason, event.backtrace)
          )
        }
      }
      is ExplorerHostEvent.Error -> {
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(
            ExplorerErrorEvent(surfaceId, id, event.code, event.message)
          )
        }
      }
      is ExplorerHostEvent.JavaScriptEvaluationResult ->
        if (eventDispatcher != null && surfaceId != null) {
          eventDispatcher.dispatchEvent(
            ExplorerJavaScriptEvaluationResultEvent(
              surfaceId = surfaceId,
              viewId = id,
              evaluationId = event.evaluationId,
              ok = event.ok,
              valueJson = event.valueJson,
              errorType = event.errorType
            )
          )
        }
      is ExplorerHostEvent.SimpleDialogRequested ->
        if (useReactNativeJavaScriptDialogs && eventDispatcher != null && surfaceId != null) {
          pendingReactNativeDialogs += event.dialogId
          eventDispatcher.dispatchEvent(
            ExplorerJavaScriptDialogRequestedEvent(
              surfaceId = surfaceId,
              viewId = id,
              dialogId = event.dialogId,
              kind = event.kind,
              message = event.message,
              defaultValue = event.defaultValue
            )
          )
        } else {
          showSimpleDialog(event)
        }
      is ExplorerHostEvent.SimpleDialogDismissed ->
        if (pendingReactNativeDialogs.remove(event.dialogId) &&
          eventDispatcher != null &&
          surfaceId != null
        ) {
          eventDispatcher.dispatchEvent(
            ExplorerJavaScriptDialogDismissedEvent(surfaceId, id, event.dialogId)
          )
        } else {
          dismissDialog(event.dialogId)
        }
      is ExplorerHostEvent.InputMethodRequested,
      is ExplorerHostEvent.InputMethodDismissed -> Unit
      is ExplorerHostEvent.SelectElementRequested -> handleSelectElementRequested(event)
      is ExplorerHostEvent.SelectElementDismissed -> handleSelectElementDismissed(event)
      is ExplorerHostEvent.ContextMenuRequested ->
        if (useReactNativeContextMenus && eventDispatcher != null && surfaceId != null) {
          pendingReactNativeContextMenus[event.contextMenuId] = event
          eventDispatcher.dispatchEvent(
            ExplorerContextMenuRequestedEvent(
              surfaceId = surfaceId,
              viewId = id,
              contextMenuId = event.contextMenuId,
              element = event.elementInfo,
              servoItems = event.items.map(::toReactNativeServoContextMenuItem)
            )
          )
        } else {
          handleContextMenuRequested(event)
        }
      is ExplorerHostEvent.ContextMenuDismissed -> {
        if (activeContextMenu?.contextMenuId != event.contextMenuId) {
          pendingReactNativeContextMenus.remove(event.contextMenuId)
        }
        handleContextMenuDismissed(event)
      }
      is ExplorerHostEvent.FilePickerRequested -> handleFilePickerRequested(event)
      is ExplorerHostEvent.FilePickerDismissed -> handleFilePickerDismissed(event)
      is ExplorerHostEvent.PermissionRequested -> handlePermissionRequested(event)
      is ExplorerHostEvent.SurfaceAttached,
      is ExplorerHostEvent.SurfaceResized,
      ExplorerHostEvent.SurfaceDetached -> Unit
    }
  }

  private fun handleWindowInsets(insets: WindowInsetsCompat) {
    val imeBottomInset =
      if (insets.isVisible(WindowInsetsCompat.Type.ime())) {
        insets.getInsets(WindowInsetsCompat.Type.ime()).bottom
      } else {
        0
      }
    post {
      if (isDisposed) {
        return@post
      }

      applyImeBottomInset(imeBottomInset)
    }
  }

  private fun dialogHostContext(): Context =
    (context as? ThemedReactContext)?.currentActivity ?: context

  override fun showInputPicker(event: ExplorerHostEvent.InputMethodRequested) {
    inputPickerDialogs.show(event)
  }

  override fun dismissInputPicker() {
    inputPickerDialogs.dismiss()
  }

  override fun onInputMethodStateChanged() {
    updateBackPressedCallback()
  }

  private fun backPressedDispatcherOwner(): OnBackPressedDispatcherOwner? =
    ((context as? ThemedReactContext)?.currentActivity as? OnBackPressedDispatcherOwner)
      ?: (context as? OnBackPressedDispatcherOwner)

  private fun registerBackPressedCallback() {
    val owner = backPressedDispatcherOwner() ?: return
    backPressedCallback.remove()
    registeredBackPressedDispatcherOwner = owner
    owner.onBackPressedDispatcher.addCallback(owner, backPressedCallback)
  }

  private fun unregisterBackPressedCallback() {
    backPressedCallback.remove()
    registeredBackPressedDispatcherOwner = null
  }

  private fun updateBackPressedCallback() {
    backPressedCallback.isEnabled =
      !isDisposed && (hasActiveInputMethod || (canGoBackInHost && isFocused))
  }

  private fun handleSelectElementRequested(event: ExplorerHostEvent.SelectElementRequested) {
    if (activeSelectElement?.selectElementId == event.selectElementId && activeSelectElementDialog != null) {
      return
    }

    dismissActiveSelectElementDialog()
    activeSelectElement = event
    showSelectElementPicker(event)
  }

  private fun handleSelectElementDismissed(event: ExplorerHostEvent.SelectElementDismissed) {
    if (activeSelectElement?.selectElementId != event.selectElementId) {
      return
    }

    dismissActiveSelectElementDialog()
    activeSelectElement = null
  }

  private fun showSelectElementPicker(event: ExplorerHostEvent.SelectElementRequested) {
    val optionButtons = mutableListOf<Pair<Int, TextView>>()
    val initialSelectedOptionId = event.selectedOptions.firstOrNull()
    val initialSelectedOptions = event.selectedOptions.toSet()
    val content =
      LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(dp(16), dp(8), dp(16), 0)
      }

    fun addOption(option: SelectElementOption, nested: Boolean) {
      val button =
        if (event.allowSelectMultiple) {
          CheckBox(context)
        } else {
          RadioButton(context)
        }.apply {
          text = option.label
          isEnabled = !option.isDisabled
          isChecked =
            if (event.allowSelectMultiple) {
              initialSelectedOptions.contains(option.id)
            } else {
              option.id == initialSelectedOptionId
            }
          if (nested) {
            setPadding(dp(12), paddingTop, paddingRight, paddingBottom)
          }
        }
      if (!event.allowSelectMultiple) {
        button.setOnClickListener {
          optionButtons.forEach { (_, candidate) ->
            if (candidate !== button) {
              (candidate as? RadioButton)?.isChecked = false
            }
          }
          (button as RadioButton).isChecked = true
        }
      }
      optionButtons += option.id to button
      content.addView(button)
    }

    for (item in event.options) {
      when (item) {
        is SelectElementOptionOrOptgroup.Option -> addOption(item.option, nested = false)
        is SelectElementOptionOrOptgroup.Optgroup -> {
          content.addView(
            TextView(context).apply {
              text = item.label
              setPadding(0, dp(8), 0, dp(4))
            }
          )
          item.options.forEach { option -> addOption(option, nested = true) }
        }
      }
    }

    val scrollView =
      ScrollView(context).apply {
        addView(
          content,
          LayoutParams(LayoutParams.MATCH_PARENT, LayoutParams.WRAP_CONTENT)
        )
      }
    var resolved = false
    fun currentSelection(): IntArray =
      optionButtons
        .filter { (_, button) ->
          when (button) {
            is CheckBox -> button.isChecked
            is RadioButton -> button.isChecked
            else -> false
          }
        }
        .map { (id, _) -> id }
        .toIntArray()
    fun resolveSelection(selectedOptions: IntArray) {
      if (resolved || activeSelectElement?.selectElementId != event.selectElementId) {
        return
      }

      resolved = true
      activeSelectElement = null
      dispatchHostEvents(binding.resolveSelectElement(event.selectElementId, selectedOptions))
      scheduleFrameCallback()
    }

    val dialog =
      AlertDialog.Builder(dialogHostContext())
        .setTitle(if (event.allowSelectMultiple) "Select options" else "Select an option")
        .setView(scrollView)
        .setPositiveButton(android.R.string.ok) { _, _ ->
          resolveSelection(currentSelection())
        }
        .setNegativeButton(android.R.string.cancel) { _, _ ->
          resolveSelection(event.selectedOptions.toIntArray())
        }
        .create()
    activeSelectElementDialog = dialog
    dialog.setOnDismissListener {
      if (activeSelectElementDialog === dialog) {
        activeSelectElementDialog = null
      }
      if (!resolved) {
        resolveSelection(event.selectedOptions.toIntArray())
      }
    }
    dialog.show()
  }

  private fun dismissActiveSelectElementDialog() {
    val dialog = activeSelectElementDialog ?: return
    activeSelectElementDialog = null
    dialog.setOnDismissListener(null)
    dialog.dismiss()
  }

  private fun toReactNativeServoContextMenuItem(item: ContextMenuItem): ReactNativeContextMenuItem =
    when (item) {
      is ContextMenuItem.Item ->
        ReactNativeContextMenuItem(
          kind = ContextMenuItemKind.ITEM,
          source = ContextMenuItemSource.SERVO,
          label = item.label,
          action = item.action,
          enabled = item.enabled
        )
      ContextMenuItem.Separator ->
        ReactNativeContextMenuItem(
          kind = ContextMenuItemKind.SEPARATOR,
          source = ContextMenuItemSource.SERVO
        )
    }

  internal fun showReactNativeContextMenu(
    contextMenuId: String,
    injectedItems: List<ReactNativeContextMenuItem>
  ) {
    val event = pendingReactNativeContextMenus.remove(contextMenuId) ?: return
    if (activeContextMenu?.contextMenuId == event.contextMenuId && activeContextMenuDialog != null) {
      return
    }

    dismissActiveContextMenuDialog()
    activeContextMenu = event
    showContextMenu(event, injectedItems)
  }

  private fun handleContextMenuRequested(event: ExplorerHostEvent.ContextMenuRequested) {
    if (activeContextMenu?.contextMenuId == event.contextMenuId && activeContextMenuDialog != null) {
      return
    }

    dismissActiveContextMenuDialog()
    activeContextMenu = event
    showContextMenu(event, emptyList())
  }

  private fun handleContextMenuDismissed(event: ExplorerHostEvent.ContextMenuDismissed) {
    if (activeContextMenu?.contextMenuId != event.contextMenuId) {
      pendingReactNativeContextMenus.remove(event.contextMenuId)
      return
    }

    dismissActiveContextMenuDialog()
    activeContextMenu = null
  }

  private fun showContextMenu(
    event: ExplorerHostEvent.ContextMenuRequested,
    injectedItems: List<ReactNativeContextMenuItem>
  ) {
    data class ContextMenuDialogItem(
      val title: String,
      val subtitle: String?,
      val action: String?,
      val enabled: Boolean,
      val source: ContextMenuItemSource,
      val separator: Boolean = false,
      val header: Boolean = false
    )

    fun itemTitle(source: ContextMenuItemSource): String =
      when (source) {
        ContextMenuItemSource.SERVO -> "Servo actions"
        ContextMenuItemSource.APP -> "App actions"
      }

    fun itemSubtitle(source: ContextMenuItemSource): String =
      when (source) {
        ContextMenuItemSource.SERVO -> "Provided by Servo"
        ContextMenuItemSource.APP -> "Injected by React Native"
      }

    fun normalizeItems(items: List<ReactNativeContextMenuItem>): List<ReactNativeContextMenuItem> {
      val normalized = mutableListOf<ReactNativeContextMenuItem>()
      var previousWasSeparator = true
      for (item in items) {
        if (item.kind == ContextMenuItemKind.SEPARATOR) {
          if (!previousWasSeparator) {
            normalized += item
            previousWasSeparator = true
          }
          continue
        }

        normalized += item
        previousWasSeparator = false
      }
      while (normalized.lastOrNull()?.kind == ContextMenuItemKind.SEPARATOR) {
        normalized.removeAt(normalized.lastIndex)
      }
      return normalized
    }

    val seenActions = mutableSetOf<String>()
    fun toDialogItems(
      items: List<ReactNativeContextMenuItem>,
      source: ContextMenuItemSource
    ): List<ContextMenuDialogItem> =
      normalizeItems(items).mapNotNull { item ->
        when (item.kind) {
          ContextMenuItemKind.SEPARATOR ->
            ContextMenuDialogItem(
              title = "────────",
              subtitle = null,
              action = null,
              enabled = false,
              source = source,
              separator = true
            )
          ContextMenuItemKind.ITEM -> {
            val action = item.action ?: return@mapNotNull null
            if (!seenActions.add(action)) {
              return@mapNotNull null
            }
            ContextMenuDialogItem(
              title = item.label ?: action,
              subtitle = itemSubtitle(source),
              action = action,
              enabled = item.enabled,
              source = source
            )
          }
        }
      }

    fun contextLabel(type: String): String =
      when (type) {
        "link" -> "Link"
        "image" -> "Image"
        "media" -> "Media"
        "input" -> "Input"
        "text" -> "Text"
        else -> "Page"
      }

    fun summaryValue(value: String?): String? = value?.trim()?.takeIf(String::isNotEmpty)

    val contextSummaryLines =
      buildList {
        add("Type: ${contextLabel(event.elementInfo.contextType)}")
        summaryValue(event.elementInfo.linkUrl)?.let { add("Link URL: $it") }
        summaryValue(event.elementInfo.imageUrl)?.let { add("Image URL: $it") }
      }

    val servoItems = toDialogItems(event.items.map(::toReactNativeServoContextMenuItem), ContextMenuItemSource.SERVO)
    val appItems = toDialogItems(injectedItems, ContextMenuItemSource.APP)
    val items =
      buildList {
        contextSummaryLines.forEach { line ->
          add(
            ContextMenuDialogItem(
              title = line,
              subtitle = null,
              action = null,
              enabled = false,
              source = ContextMenuItemSource.SERVO,
              header = true
            )
          )
        }
        if (contextSummaryLines.isNotEmpty() && (servoItems.isNotEmpty() || appItems.isNotEmpty())) {
          add(
            ContextMenuDialogItem(
              title = "────────",
              subtitle = null,
              action = null,
              enabled = false,
              source = ContextMenuItemSource.SERVO,
              separator = true
            )
          )
        }
        if (servoItems.isNotEmpty()) {
          add(
            ContextMenuDialogItem(
              title = itemTitle(ContextMenuItemSource.SERVO),
              subtitle = null,
              action = null,
              enabled = false,
              source = ContextMenuItemSource.SERVO,
              header = true
            )
          )
          addAll(servoItems)
        }
        if (appItems.isNotEmpty()) {
          if (servoItems.isNotEmpty()) {
            add(
              ContextMenuDialogItem(
                title = "────────",
                subtitle = null,
                action = null,
                enabled = false,
                source = ContextMenuItemSource.APP,
                separator = true
              )
            )
          }
          add(
            ContextMenuDialogItem(
              title = itemTitle(ContextMenuItemSource.APP),
              subtitle = null,
              action = null,
              enabled = false,
              source = ContextMenuItemSource.APP,
              header = true
            )
          )
          addAll(appItems)
        }
      }
    if (items.none { it.action != null && it.enabled }) {
      activeContextMenu = null
      sendControllerCommand(dismissContextMenuCommandJson(event.contextMenuId))
      return
    }

    val adapter =
      object : ArrayAdapter<ContextMenuDialogItem>(
        context,
        android.R.layout.simple_list_item_2,
        items
      ) {
        override fun areAllItemsEnabled(): Boolean = false

        override fun isEnabled(position: Int): Boolean {
          val item = items[position]
          return item.enabled && item.action != null
        }

        override fun getView(position: Int, convertView: View?, parent: ViewGroup): View {
          val view = super.getView(position, convertView, parent)
          val item = items[position]
          val titleView = view.findViewById<TextView>(android.R.id.text1)
          val subtitleView = view.findViewById<TextView>(android.R.id.text2)
          titleView.text = item.title
          titleView.isEnabled = item.enabled
          subtitleView.text = item.subtitle.orEmpty()
          subtitleView.visibility = if (item.subtitle == null) View.GONE else View.VISIBLE
          subtitleView.isEnabled = item.enabled
          if (item.header) {
            titleView.setTextColor(Color.parseColor("#94A3B8"))
          } else if (item.separator) {
            titleView.setTextColor(Color.parseColor("#334155"))
          } else if (item.enabled) {
            titleView.setTextColor(Color.parseColor("#0F172A"))
          } else {
            titleView.setTextColor(Color.parseColor("#94A3B8"))
          }
          return view
        }
      }

    fun selectedItemFor(dialogItem: ContextMenuDialogItem): ReactNativeContextMenuItem? =
      dialogItem.action?.let { action ->
        ReactNativeContextMenuItem(
          kind = ContextMenuItemKind.ITEM,
          source = dialogItem.source,
          label = dialogItem.title,
          action = action,
          enabled = dialogItem.enabled
        )
      }

    var resolved = false
    fun resolve(dialogItem: ContextMenuDialogItem) {
      val selectedItem = selectedItemFor(dialogItem) ?: return
      if (resolved || activeContextMenu?.contextMenuId != event.contextMenuId) {
        return
      }

      resolved = true
      activeContextMenu = null
      if (selectedItem.source == ContextMenuItemSource.SERVO) {
        sendControllerCommand(
          resolveContextMenuCommandJson(event.contextMenuId, selectedItem.action.orEmpty())
        )
      } else {
        sendControllerCommand(dismissContextMenuCommandJson(event.contextMenuId))
      }
      dispatchContextMenuItemSelected(selectedItem, event.elementInfo)
    }

    fun dismiss() {
      if (resolved || activeContextMenu?.contextMenuId != event.contextMenuId) {
        return
      }

      resolved = true
      activeContextMenu = null
      sendControllerCommand(dismissContextMenuCommandJson(event.contextMenuId))
    }

    val dialog =
      AlertDialog.Builder(dialogHostContext())
        .setTitle("${contextLabel(event.elementInfo.contextType)} menu")
        .setAdapter(adapter) { _, which ->
          items.getOrNull(which)?.let(::resolve)
        }
        .create()
    activeContextMenuDialog = dialog
    dialog.setOnDismissListener {
      if (activeContextMenuDialog === dialog) {
        activeContextMenuDialog = null
      }
      if (!resolved) {
        dismiss()
      }
    }
    dialog.setOnCancelListener {
      dismiss()
    }
    dialog.show()
  }

  private fun controllerCommandJson(
    command: String,
    populate: JSONObject.() -> Unit = {}
  ): String =
    JSONObject()
      .apply {
        put("version", 1)
        put("command", command)
        populate()
      }
      .toString()

  private fun evaluationIdForJavaScriptEvaluationCommand(commandJson: String): String? =
    runCatching { JSONObject(commandJson) }
      .getOrNull()
      ?.takeIf { it.optString("command") == "evaluateJavaScript" }
      ?.optString("evaluationId")
      ?.takeIf { it.isNotBlank() }

  private fun isJavaScriptEvaluationDispatchReady(): Boolean = !isDisposed && isFrameLoopActive

  private fun javascriptEvaluationErrorTypeForControllerStatus(status: Int): String =
    when (status) {
      STATUS_NULL_POINTER,
      STATUS_INVALID_CONTROLLER_HANDLE,
      STATUS_EXPIRED_CONTROLLER_HANDLE -> "WebViewNotReady"
      STATUS_BACKEND_ERROR -> "InternalError"
      else -> "InternalError"
    }

  private fun resolveNavigationRequestCommandJson(navigationId: String, allow: Boolean): String =
    controllerCommandJson("resolveNavigationRequest") {
      put("navigationId", navigationId)
      put("allow", allow)
    }

  private fun resolveSimpleDialogCommandJson(
    dialogId: String,
    action: Int,
    promptValue: String?
  ): String =
    controllerCommandJson("resolveSimpleDialog") {
      put("dialogId", dialogId)
      put("confirmed", action == SIMPLE_DIALOG_ACTION_CONFIRM)
      put("promptValue", promptValue)
    }

  private fun resolveContextMenuCommandJson(contextMenuId: String, action: String): String =
    controllerCommandJson("resolveContextMenu") {
      put("contextMenuId", contextMenuId)
      put("action", action)
    }

  private fun dismissContextMenuCommandJson(contextMenuId: String): String =
    controllerCommandJson("dismissContextMenu") {
      put("contextMenuId", contextMenuId)
    }

  private fun dispatchContextMenuItemSelected(
    item: ReactNativeContextMenuItem,
    element: ContextMenuElementInformation
  ) {
    val reactContext = context as? ThemedReactContext ?: return
    val eventDispatcher = UIManagerHelper.getEventDispatcher(reactContext) ?: return
    val surfaceId = UIManagerHelper.getSurfaceId(reactContext)
    eventDispatcher.dispatchEvent(ExplorerContextMenuItemSelectedEvent(surfaceId, id, item, element))
  }

  private fun dismissActiveContextMenuDialog() {
    val dialog = activeContextMenuDialog ?: return
    activeContextMenuDialog = null
    dialog.setOnDismissListener(null)
    dialog.setOnCancelListener(null)
    dialog.dismiss()
  }

  private fun handleFilePickerRequested(event: ExplorerHostEvent.FilePickerRequested) {
    if (activeFilePicker?.filePickerId == event.filePickerId) {
      return
    }

    activeFilePicker = event
    launchFilePicker(event)
  }

  private fun handleFilePickerDismissed(event: ExplorerHostEvent.FilePickerDismissed) {
    if (activeFilePicker?.filePickerId != event.filePickerId) {
      return
    }

    clearActiveFilePicker()
  }

  private fun launchFilePicker(event: ExplorerHostEvent.FilePickerRequested) {
    val reactContext = context as? ThemedReactContext
    val activity = reactContext?.currentActivity
    if (activity == null) {
      dismissFilePicker(event.filePickerId)
      return
    }

    registerFilePickerActivityListener()

    val intent =
      Intent(Intent.ACTION_OPEN_DOCUMENT).apply {
        addCategory(Intent.CATEGORY_OPENABLE)
        putExtra(Intent.EXTRA_ALLOW_MULTIPLE, event.allowSelectMultiple)
        val mimeTypes = mimeTypesForFilterPatterns(event.filterPatterns)
        when (mimeTypes.size) {
          0 -> type = "*/*"
          1 -> type = mimeTypes.single()
          else -> {
            type = "*/*"
            putExtra(Intent.EXTRA_MIME_TYPES, mimeTypes.toTypedArray())
          }
        }
      }

    try {
      activity.startActivityForResult(intent, FILE_PICKER_REQUEST_CODE)
    } catch (_: ActivityNotFoundException) {
      dismissFilePicker(event.filePickerId)
    }
  }

  private fun handleFilePickerResult(resultCode: Int, data: Intent?) {
    val pendingFilePicker = activeFilePicker ?: return
    if (resultCode != Activity.RESULT_OK) {
      dismissFilePicker(pendingFilePicker.filePickerId)
      return
    }

    val selectedUris = extractSelectedUris(data)
    if (selectedUris.isEmpty()) {
      dismissFilePicker(pendingFilePicker.filePickerId)
      return
    }

    Thread {
      val copiedPaths = copySelectedUrisToCache(selectedUris)
      post {
        if (isDisposed || activeFilePicker?.filePickerId != pendingFilePicker.filePickerId) {
          return@post
        }
        if (copiedPaths == null) {
          dismissFilePicker(pendingFilePicker.filePickerId)
          return@post
        }

        dispatchHostEvents(
          binding.resolveFilePicker(pendingFilePicker.filePickerId, copiedPaths.toTypedArray())
        )
        scheduleFrameCallback()
        clearActiveFilePicker()
      }
    }.start()
  }

  private fun extractSelectedUris(data: Intent?): List<Uri> {
    if (data == null) {
      return emptyList()
    }

    val uris = mutableListOf<Uri>()
    data.data?.let(uris::add)
    val clipData = data.clipData
    if (clipData != null) {
      for (index in 0 until clipData.itemCount) {
        clipData.getItemAt(index)?.uri?.let(uris::add)
      }
    }
    return uris.distinct()
  }

  private fun copySelectedUrisToCache(selectedUris: List<Uri>): List<String>? {
    val resolver = context.contentResolver
    val destinationDir =
      File(filePickerCacheRoot, "selection-${System.currentTimeMillis()}").apply {
        mkdirs()
      }
    if (!destinationDir.isDirectory) {
      return null
    }

    val copiedFiles = mutableListOf<String>()
    try {
      for ((index, uri) in selectedUris.withIndex()) {
        val destinationFile = File(destinationDir, "${index}-${displayNameForUri(resolver, uri, index)}")
        val input =
          resolver.openInputStream(uri) ?: run {
            destinationDir.deleteRecursively()
            return null
          }
        input.use {
          destinationFile.outputStream().use { output ->
            it.copyTo(output)
          }
        }
        copiedFiles += destinationFile.absolutePath
      }
    } catch (_: IOException) {
      destinationDir.deleteRecursively()
      return null
    }

    return copiedFiles
  }

  private fun displayNameForUri(resolver: ContentResolver, uri: Uri, index: Int): String {
    val displayName =
      resolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
        if (cursor.moveToFirst()) {
          cursor.getString(0)
        } else {
          null
        }
      }

    val fallbackName =
      when {
        !displayName.isNullOrBlank() -> displayName
        !uri.lastPathSegment.isNullOrBlank() -> uri.lastPathSegment.orEmpty()
        else -> buildString {
          append("selected-file-")
          append(index)
          resolver.getType(uri)
            ?.let(MimeTypeMap.getSingleton()::getExtensionFromMimeType)
            ?.takeIf { it.isNotBlank() }
            ?.let { extension ->
              append('.')
              append(extension)
            }
        }
      }

    return fallbackName
      .replace(Regex("""[\\/:*?"<>|]"""), "_")
      .ifBlank { "selected-file-$index" }
  }

  private fun mimeTypesForFilterPatterns(filterPatterns: List<String>): List<String> =
    filterPatterns
      .mapNotNull { pattern ->
        val normalizedPattern = pattern.trim().lowercase(Locale.US)
        when {
          normalizedPattern.isBlank() -> null
          normalizedPattern.contains('/') -> normalizedPattern
          else ->
            MimeTypeMap
              .getSingleton()
              .getMimeTypeFromExtension(normalizedPattern.removePrefix("."))
        }
      }
      .distinct()

  private fun dismissFilePicker(filePickerId: String) {
    dispatchHostEvents(binding.dismissFilePicker(filePickerId))
    scheduleFrameCallback()
    clearActiveFilePicker()
  }

  private fun clearActiveFilePicker() {
    activeFilePicker = null
  }

  private fun handlePermissionRequested(event: ExplorerHostEvent.PermissionRequested) {
    if (activePermissionRequest == event && activePermissionDialog != null) {
      return
    }

    dismissActivePermissionDialog()
    activePermissionRequest = event
    showPermissionDialog(event)
  }

  private fun showPermissionDialog(event: ExplorerHostEvent.PermissionRequested) {
    var resolved = false

    fun resolve(allow: Boolean) {
      if (resolved || activePermissionRequest != event) {
        return
      }

      resolved = true
      activePermissionRequest = null
      dispatchHostEvents(binding.resolvePermission(allow))
      scheduleFrameCallback()
    }

    val title =
      event.permission
        .replaceFirstChar { if (it.isLowerCase()) it.titlecase(Locale.US) else it.toString() } +
        " permission"
    val dialog =
      AlertDialog.Builder(dialogHostContext())
        .setTitle(if (event.permission.isBlank()) "Permission request" else title)
        .setMessage("Allow ${event.origin.ifBlank { "this page" }} to access ${event.permission}?")
        .setPositiveButton("Allow") { _, _ -> resolve(true) }
        .setNegativeButton("Deny") { _, _ -> resolve(false) }
        .create()
    activePermissionDialog = dialog
    dialog.setOnDismissListener {
      if (activePermissionDialog === dialog) {
        activePermissionDialog = null
      }
      if (!resolved) {
        resolve(false)
      }
    }
    dialog.setOnCancelListener {
      resolve(false)
    }
    dialog.show()
  }

  private fun denyPendingPermissionRequest() {
    val activeRequest = activePermissionRequest
    if (activeRequest == null && !binding.hasPendingPermissionRequest()) {
      return
    }

    activePermissionRequest = null
    binding.resolvePermission(false)
  }

  private fun dismissActivePermissionDialog() {
    val dialog = activePermissionDialog ?: return
    activePermissionDialog = null
    dialog.setOnDismissListener(null)
    dialog.setOnCancelListener(null)
    dialog.dismiss()
  }

  private fun registerFilePickerActivityListener() {
    if (filePickerListenerRegistered) {
      return
    }

    val reactContext = context as? ThemedReactContext ?: return
    reactContext.addActivityEventListener(filePickerActivityListener)
    filePickerListenerRegistered = true
  }

  private fun unregisterFilePickerActivityListener() {
    if (!filePickerListenerRegistered) {
      return
    }

    val reactContext = context as? ThemedReactContext ?: return
    reactContext.removeActivityEventListener(filePickerActivityListener)
    filePickerListenerRegistered = false
  }

  private fun showSimpleDialog(event: ExplorerHostEvent.SimpleDialogRequested) {
    dismissDialog(event.dialogId)

    val builder = AlertDialog.Builder(dialogHostContext())
      .setTitle("JavaScript dialog")
      .setMessage(event.message)
      .setCancelable(false)

    when (event.kind) {
      "alert" -> {
        builder.setPositiveButton(android.R.string.ok) { _, _ ->
          activeDialogs.remove(event.dialogId)
          resolveSimpleDialog(event.dialogId, SIMPLE_DIALOG_ACTION_CONFIRM, null)
        }
      }
      "confirm" -> {
        builder
          .setPositiveButton(android.R.string.ok) { _, _ ->
            activeDialogs.remove(event.dialogId)
            resolveSimpleDialog(event.dialogId, SIMPLE_DIALOG_ACTION_CONFIRM, null)
          }
          .setNegativeButton(android.R.string.cancel) { _, _ ->
            activeDialogs.remove(event.dialogId)
            resolveSimpleDialog(event.dialogId, SIMPLE_DIALOG_ACTION_DISMISS, null)
          }
      }
      "prompt" -> {
        val promptField =
          EditText(context).apply {
            setText(event.defaultValue.orEmpty())
            setSelection(text.length)
          }
        builder
          .setView(promptField)
          .setPositiveButton(android.R.string.ok) { _, _ ->
            activeDialogs.remove(event.dialogId)
            resolveSimpleDialog(
              event.dialogId,
              SIMPLE_DIALOG_ACTION_CONFIRM,
              promptField.text?.toString().orEmpty()
            )
          }
          .setNegativeButton(android.R.string.cancel) { _, _ ->
            activeDialogs.remove(event.dialogId)
            resolveSimpleDialog(event.dialogId, SIMPLE_DIALOG_ACTION_DISMISS, null)
          }
      }
      else -> {
        resolveSimpleDialog(event.dialogId, SIMPLE_DIALOG_ACTION_DISMISS, null)
        return
      }
    }

    val dialog = builder.create()
    dialog.setOnDismissListener {
      activeDialogs.remove(event.dialogId)
    }
    activeDialogs[event.dialogId] = dialog
    dialog.show()
  }

  private fun resolveSimpleDialog(dialogId: String, action: Int, promptValue: String?) {
    sendControllerCommand(resolveSimpleDialogCommandJson(dialogId, action, promptValue))
  }

  private fun dismissDialog(dialogId: String) {
    activeDialogs.remove(dialogId)?.dismiss()
  }

  private fun resolveAndDismissAllDialogs() {
    val dialogIds = (activeDialogs.keys + pendingReactNativeDialogs).distinct()
    dialogIds.forEach { dialogId ->
      binding.resolveSimpleDialog(dialogId, SIMPLE_DIALOG_ACTION_DISMISS, null)
    }
    val dialogs = activeDialogs.values.toList()
    activeDialogs.clear()
    pendingReactNativeDialogs.clear()
    dialogs.forEach(AlertDialog::dismiss)
  }

  private fun dp(value: Int): Int = (value * resources.displayMetrics.density).roundToInt()

  private fun dispatchControllerReady() {
    val reactContext = context as? ThemedReactContext ?: return
    val eventDispatcher = UIManagerHelper.getEventDispatcher(reactContext) ?: return
    val surfaceId = UIManagerHelper.getSurfaceId(reactContext)
    dispatchControllerReady(eventDispatcher, surfaceId)
  }

  private fun dispatchControllerReady(
    eventDispatcher: com.facebook.react.uimanager.events.EventDispatcher,
    surfaceId: Int
  ) {
    if (controllerReadyDispatched || isDisposed || id == View.NO_ID) {
      return
    }

    val controllerHandle = binding.controllerHandle() ?: return
    controllerReadyDispatched = true
    eventDispatcher.dispatchEvent(ExplorerControllerReadyEvent(surfaceId, id, controllerHandle))
  }
}
