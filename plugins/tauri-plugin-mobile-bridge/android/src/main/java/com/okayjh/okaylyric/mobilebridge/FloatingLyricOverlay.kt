package com.okayjh.okaylyric.mobilebridge

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.provider.Settings
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.widget.LinearLayout
import android.widget.TextView

/**
 * Android 系统级悬浮歌词条：圆角深色半透明底板、支持拖动与触摸穿透锁定。
 */
class FloatingLyricOverlay(private val context: Context) {
    private val windowManager =
        context.getSystemService(Context.WINDOW_SERVICE) as WindowManager

    private var container: LinearLayout? = null
    private var headerView: TextView? = null
    private var mainLineView: TextView? = null
    private var subLineView: TextView? = null
    private var layoutParams: WindowManager.LayoutParams? = null
    private var isShown = false
    private var clickThrough = false

    fun canDraw(): Boolean = Settings.canDrawOverlays(context)

    @SuppressLint("ClickableViewAccessibility")
    fun show(clickThroughEnabled: Boolean): Boolean {
        if (!canDraw()) return false
        clickThrough = clickThroughEnabled
        if (isShown && container != null && layoutParams != null) {
            updateFlags()
            return true
        }

        val density = context.resources.displayMetrics.density
        val padH = (16 * density).toInt()
        val padV = (10 * density).toInt()
        val maxWidth = (context.resources.displayMetrics.widthPixels * 0.90f).toInt()

        val bg = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = 16f * density
            setColor(Color.argb(206, 22, 16, 30))
            setStroke((1 * density).toInt().coerceAtLeast(1), Color.argb(46, 255, 255, 255))
        }

        val header = TextView(context).apply {
            setTextColor(Color.argb(170, 255, 255, 255))
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.CENTER_HORIZONTAL
            text = "OKayLyric"
        }

        val mainLine = TextView(context).apply {
            setTextColor(Color.WHITE)
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 17f)
            setTypeface(Typeface.DEFAULT_BOLD)
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.CENTER_HORIZONTAL
            text = "等待播放音乐"
        }

        val subLine = TextView(context).apply {
            setTextColor(Color.argb(185, 255, 255, 255))
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.CENTER_HORIZONTAL
            visibility = View.GONE
        }

        val box = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            background = bg
            setPadding(padH, padV, padH, padV)
            addView(header)
            addView(mainLine)
            addView(subLine)
        }

        val flags = buildFlags(clickThroughEnabled)
        val params = WindowManager.LayoutParams(
            maxWidth,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            flags,
            PixelFormat.TRANSLUCENT
        ).apply {
            gravity = Gravity.TOP or Gravity.CENTER_HORIZONTAL
            x = 0
            y = (76 * density).toInt()
        }

        var initialX = 0
        var initialY = 0
        var downRawX = 0f
        var downRawY = 0f

        box.setOnTouchListener { _, event ->
            if (clickThrough) return@setOnTouchListener false
            when (event.action) {
                MotionEvent.ACTION_DOWN -> {
                    initialX = params.x
                    initialY = params.y
                    downRawX = event.rawX
                    downRawY = event.rawY
                    true
                }
                MotionEvent.ACTION_MOVE -> {
                    params.x = initialX + (event.rawX - downRawX).toInt()
                    params.y = initialY + (event.rawY - downRawY).toInt()
                    try {
                        windowManager.updateViewLayout(box, params)
                    } catch (ex: Exception) {
                        // 忽略视图移除竞态
                    }
                    true
                }
                else -> false
            }
        }

        try {
            windowManager.addView(box, params)
            container = box
            headerView = header
            mainLineView = mainLine
            subLineView = subLine
            layoutParams = params
            isShown = true
            return true
        } catch (ex: Exception) {
            return false
        }
    }

    fun hide() {
        val box = container ?: return
        if (isShown) {
            try {
                windowManager.removeView(box)
            } catch (ex: Exception) {
                // 忽略重复移除
            }
        }
        container = null
        headerView = null
        mainLineView = null
        subLineView = null
        layoutParams = null
        isShown = false
    }

    fun updateLyric(
        title: String,
        artist: String,
        currentLine: String,
        nextLine: String,
        translation: String
    ) {
        if (!isShown) return
        val trackText = if (title.isNotEmpty() && artist.isNotEmpty()) {
            "$title - $artist"
        } else if (title.isNotEmpty()) {
            title
        } else {
            "OKayLyric"
        }
        headerView?.text = trackText
        mainLineView?.text = currentLine.ifEmpty { "等待播放音乐" }

        val secondary = translation.ifEmpty { nextLine }
        if (secondary.isNotEmpty()) {
            subLineView?.text = secondary
            subLineView?.visibility = View.VISIBLE
        } else {
            subLineView?.visibility = View.GONE
        }
    }

    private fun updateFlags() {
        val box = container ?: return
        val params = layoutParams ?: return
        params.flags = buildFlags(clickThrough)
        try {
            windowManager.updateViewLayout(box, params)
        } catch (ex: Exception) {
            // 忽略窗口更新失败
        }
    }

    private fun buildFlags(passThrough: Boolean): Int {
        var flags = WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
            WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN
        if (passThrough) {
            flags = flags or WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
        }
        return flags
    }
}
