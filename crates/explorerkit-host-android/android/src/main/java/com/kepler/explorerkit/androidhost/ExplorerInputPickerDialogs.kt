package com.kepler.explorerkit.androidhost

import android.app.AlertDialog
import android.app.DatePickerDialog
import android.app.TimePickerDialog
import android.content.Context
import android.content.DialogInterface
import android.content.res.Resources
import android.graphics.Color
import android.view.View
import android.widget.FrameLayout.LayoutParams
import android.widget.LinearLayout
import android.widget.SeekBar
import android.widget.TextView
import java.time.LocalDate
import java.time.LocalDateTime
import java.time.LocalTime
import java.time.YearMonth
import kotlin.math.roundToInt

/**
 * Proof-only picker dialogs for date, time, color, month and week inputs, shared by repo-local
 * consumers.
 *
 * [ExplorerHostView] shows no UI of its own. A host that wants these stock dialogs creates one
 * instance and calls it from `ExplorerHostView.showInputPicker` and
 * `ExplorerHostView.dismissInputPicker`. A picked value goes back to the page through
 * [commitValue], then [dismissInputMethod] closes the request. It is intentionally not a stable
 * public Kotlin SDK or AAR API.
 *
 * @param view the host view; it supplies the widget context, resources and the main-thread queue.
 * @param dialogContext the context that owns the dialogs, usually the activity.
 * @param isRequestActive whether the input method request with this id is still the open one.
 * @param commitValue sends the picked value to the page.
 * @param dismissInputMethod closes the page's open input method request.
 */
class ExplorerInputPickerDialogs(
  private val view: View,
  private val dialogContext: () -> Context,
  private val isRequestActive: (inputMethodId: String) -> Boolean,
  private val commitValue: (value: String) -> Unit,
  private val dismissInputMethod: () -> Unit
) {
  private val context: Context
    get() = view.context
  private var activeInputPickerDialog: AlertDialog? = null
  private var activeInputPickerId: String? = null

  /**
   * Shows the picker for a date, time, color, month or week input. Asking again for the request
   * that is already showing keeps its dialog.
   */
  fun show(event: ExplorerHostEvent.InputMethodRequested) {
    if (activeInputPickerId == event.inputMethodId && activeInputPickerDialog != null) {
      return
    }

    dismiss()
    when (event.type) {
      "color" -> showColorPicker(event)
      "date" -> showDatePicker(event)
      "datetime-local" -> showDateTimeLocalPicker(event)
      "month" -> showMonthPicker(event)
      "time" -> showTimePicker(event)
      "week" -> showWeekPicker(event)
      else -> Unit
    }
  }

  private fun showColorPicker(event: ExplorerHostEvent.InputMethodRequested) {
    var selectedColor = ExplorerInputPickerValues.initialColorValue(event.text)
    val padding = dp(16)
    val preview =
      View(context).apply {
        layoutParams = LinearLayout.LayoutParams(
          LayoutParams.MATCH_PARENT,
          dp(48)
        )
        setBackgroundColor(Color.rgb(selectedColor.red, selectedColor.green, selectedColor.blue))
      }
    val valueLabel =
      TextView(context).apply {
        text = selectedColor.hex()
        setPadding(0, dp(12), 0, dp(8))
      }
    val container =
      LinearLayout(context).apply {
        orientation = LinearLayout.VERTICAL
        setPadding(padding, padding, padding, 0)
        addView(preview)
        addView(valueLabel)
      }
    fun updateSelectedColor(color: ExplorerColorValue) {
      selectedColor = color
      valueLabel.text = color.hex()
      preview.setBackgroundColor(Color.rgb(color.red, color.green, color.blue))
    }
    container.addView(createColorSlider("Red", selectedColor.red) { value ->
      updateSelectedColor(selectedColor.copy(red = value))
    })
    container.addView(createColorSlider("Green", selectedColor.green) { value ->
      updateSelectedColor(selectedColor.copy(green = value))
    })
    container.addView(createColorSlider("Blue", selectedColor.blue) { value ->
      updateSelectedColor(selectedColor.copy(blue = value))
    })

    val dialog =
      AlertDialog.Builder(dialogContext())
        .setTitle("Pick a color")
        .setView(container)
        .setPositiveButton(android.R.string.ok) { _, _ ->
          commitValue(selectedColor.hex())
          dismissInputMethod()
        }
        .setNegativeButton(android.R.string.cancel) { _, _ ->
          dismissInputMethod()
        }
        .create()
    dialog.setOnCancelListener {
      dismissInputMethod()
    }
    showInputPickerDialog(event.inputMethodId, dialog)
  }

  private fun createColorSlider(
    label: String,
    initialValue: Int,
    onChanged: (Int) -> Unit
  ): View =
    LinearLayout(context).apply {
      orientation = LinearLayout.VERTICAL
      addView(
        TextView(context).apply {
          text = "$label: $initialValue"
        }
      )
      val sliderLabel = getChildAt(0) as TextView
      addView(
        SeekBar(context).apply {
          max = 255
          progress = initialValue
          setOnSeekBarChangeListener(
            object : SeekBar.OnSeekBarChangeListener {
              override fun onProgressChanged(seekBar: SeekBar?, progress: Int, fromUser: Boolean) {
                sliderLabel.text = "$label: $progress"
                onChanged(progress)
              }

              override fun onStartTrackingTouch(seekBar: SeekBar?) = Unit

              override fun onStopTrackingTouch(seekBar: SeekBar?) = Unit
            }
          )
        }
      )
    }

  private fun showDatePicker(event: ExplorerHostEvent.InputMethodRequested) {
    val initialDate = ExplorerInputPickerValues.initialDate(event.text, LocalDate.now())
    val dialog =
      createDatePickerDialog("Pick a date", initialDate) { selectedDate ->
        commitValue(ExplorerInputPickerValues.formatDate(selectedDate))
        dismissInputMethod()
      }
    showInputPickerDialog(event.inputMethodId, dialog)
  }

  private fun showDateTimeLocalPicker(event: ExplorerHostEvent.InputMethodRequested) {
    val initialDateTime = ExplorerInputPickerValues.initialDateTimeLocal(event.text, LocalDateTime.now())
    val dateDialog =
      createDatePickerDialog("Pick a date", initialDateTime.toLocalDate()) { selectedDate ->
        view.post {
          if (!isRequestActive(event.inputMethodId)) {
            return@post
          }
          val timeDialog =
            createTimePickerDialog("Pick a time", initialDateTime.toLocalTime()) { selectedTime ->
              commitValue(
                ExplorerInputPickerValues.formatDateTimeLocal(LocalDateTime.of(selectedDate, selectedTime))
              )
              dismissInputMethod()
            }
          showInputPickerDialog(event.inputMethodId, timeDialog)
        }
      }
    showInputPickerDialog(event.inputMethodId, dateDialog)
  }

  private fun showMonthPicker(event: ExplorerHostEvent.InputMethodRequested) {
    val initialMonth = ExplorerInputPickerValues.initialMonth(event.text, YearMonth.now())
    val dialog =
      createDatePickerDialog(
        title = "Pick a month",
        initialDate = initialMonth.atDay(1),
        hideDay = true
      ) { selectedDate ->
        commitValue(
          ExplorerInputPickerValues.formatMonth(YearMonth.of(selectedDate.year, selectedDate.month))
        )
        dismissInputMethod()
      }
    showInputPickerDialog(event.inputMethodId, dialog)
  }

  private fun showTimePicker(event: ExplorerHostEvent.InputMethodRequested) {
    val initialTime = ExplorerInputPickerValues.initialTime(event.text, LocalTime.now())
    val dialog =
      createTimePickerDialog("Pick a time", initialTime) { selectedTime ->
        commitValue(ExplorerInputPickerValues.formatTime(selectedTime))
        dismissInputMethod()
      }
    showInputPickerDialog(event.inputMethodId, dialog)
  }

  private fun showWeekPicker(event: ExplorerHostEvent.InputMethodRequested) {
    val initialDate = ExplorerInputPickerValues.initialWeekDate(event.text, LocalDate.now())
    val dialog =
      createDatePickerDialog("Pick a week", initialDate) { selectedDate ->
        commitValue(ExplorerInputPickerValues.formatWeek(selectedDate))
        dismissInputMethod()
      }
    showInputPickerDialog(event.inputMethodId, dialog)
  }

  private fun createDatePickerDialog(
    title: String,
    initialDate: LocalDate,
    hideDay: Boolean = false,
    onDatePicked: (LocalDate) -> Unit
  ): DatePickerDialog =
    DatePickerDialog(
      dialogContext(),
      { _, year, monthOfYear, dayOfMonth ->
        onDatePicked(LocalDate.of(year, monthOfYear + 1, dayOfMonth))
      },
      initialDate.year,
      initialDate.monthValue - 1,
      initialDate.dayOfMonth
    ).apply {
      setTitle(title)
      setButton(DialogInterface.BUTTON_NEGATIVE, context.getString(android.R.string.cancel)) { _, _ ->
        dismissInputMethod()
      }
      setOnCancelListener {
        dismissInputMethod()
      }
      if (hideDay) {
        val dayFieldId = Resources.getSystem().getIdentifier("day", "id", "android")
        datePicker.findViewById<View>(dayFieldId)?.visibility = View.GONE
      }
    }

  private fun createTimePickerDialog(
    title: String,
    initialTime: LocalTime,
    onTimePicked: (LocalTime) -> Unit
  ): TimePickerDialog =
    TimePickerDialog(
      dialogContext(),
      { _, hourOfDay, minute ->
        onTimePicked(LocalTime.of(hourOfDay, minute))
      },
      initialTime.hour,
      initialTime.minute,
      true
    ).apply {
      setTitle(title)
      setButton(DialogInterface.BUTTON_NEGATIVE, context.getString(android.R.string.cancel)) { _, _ ->
        dismissInputMethod()
      }
      setOnCancelListener {
        dismissInputMethod()
      }
    }

  private fun showInputPickerDialog(inputMethodId: String, dialog: AlertDialog) {
    activeInputPickerId = inputMethodId
    activeInputPickerDialog = dialog
    dialog.setOnDismissListener {
      if (activeInputPickerDialog === dialog) {
        activeInputPickerDialog = null
        activeInputPickerId = null
      }
    }
    dialog.show()
  }

  /** Closes the open picker without answering. Does nothing when none is open. */
  fun dismiss() {
    val dialog = activeInputPickerDialog ?: return
    activeInputPickerDialog = null
    activeInputPickerId = null
    dialog.setOnDismissListener(null)
    dialog.setOnCancelListener(null)
    dialog.dismiss()
  }

  private fun dp(value: Int): Int = (value * view.resources.displayMetrics.density).roundToInt()
}
