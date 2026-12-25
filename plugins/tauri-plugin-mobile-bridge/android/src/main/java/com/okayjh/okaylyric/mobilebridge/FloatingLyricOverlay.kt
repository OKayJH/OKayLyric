package com.okayjh.okaylyric.mobilebridge

import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.Rect
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.provider.Settings
import android.text.TextUtils
import android.util.TypedValue
import android.view.Gravity
import android.view.MotionEvent
import android.view.View
import android.view.WindowManager
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.TextView
import kotlin.math.hypot

/**
 * Android 系统级 iOS 风格悬浮歌词条：
 * - 支持拖向屏幕左右边缘自动贴边收起为侧边小浮标，轻点或向内拖出即可展开；
 * - 展开态轻点悬浮窗或点击右上角返回入口可立即切回 OKayLyric 主界面；
 * - 支持 0%~100% 透明度（0% 完全透明仅留带投影纯歌词）、单行/双行/多行布局及浅色/深色主题。
 */
class FloatingLyricOverlay(private val context: Context) {
    private enum class DockSide { LEFT, RIGHT }

    private val windowManager =
        context.getSystemService(Context.WINDOW_SERVICE) as WindowManager

    private var rootFrame: FrameLayout? = null
    private var expandedBox: LinearLayout? = null
    private var headerBar: LinearLayout? = null
    private var dockBtn: TextView? = null
    private var headerView: TextView? = null
    private var returnBtn: TextView? = null
    private var prevLineView: TextView? = null
    private var mainLineView: TextView? = null
    private var transLineView: TextView? = null
    private var nextLineView: TextView? = null

    private var collapsedPill: LinearLayout? = null
    private var collapsedGlyph: TextView? = null
    private var collapsedArrow: TextView? = null

    private var layoutParams: WindowManager.LayoutParams? = null
    private var isShown = false
    private var clickThrough = false
    private var isCollapsed = false
    private var dockSide = DockSide.RIGHT

    private var expandedWidth = 0
    private var expandedX = 0
    private var expandedY = 0

    private var lastTitle = ""
    private var lastArtist = ""
    private var lastPrevLine = ""
    private var lastCurrentLine = "等待播放音乐"
    private var lastNextLine = ""
    private var lastTranslation = ""
    private var currentLayout = "multi"
    private var currentOpacityPct = 88
    private var currentTheme = "frost-light"

    fun canDraw(): Boolean = Settings.canDrawOverlays(context)

    @SuppressLint("ClickableViewAccessibility")
    fun show(clickThroughEnabled: Boolean): Boolean {
        if (!canDraw()) return false
        clickThrough = clickThroughEnabled
        if (isShown && rootFrame != null && layoutParams != null) {
            updateFlags()
            applyVisualStyle()
            refreshTexts()
            return true
        }

        val dm = context.resources.displayMetrics
        val density = dm.density
        val screenW = dm.widthPixels
        expandedWidth = (screenW * 0.90f).toInt()
        expandedX = ((screenW - expandedWidth) / 2).coerceAtLeast(0)
        expandedY = (76 * density).toInt()
        isCollapsed = false

        val padH = (14 * density).toInt()
        val padV = (10 * density).toInt()
        val actionSize = (24 * density).toInt()

        val dockButton = TextView(context).apply {
            text = "‹"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 14f)
            setTypeface(Typeface.DEFAULT_BOLD)
            gravity = Gravity.CENTER
            minWidth = actionSize
            minHeight = actionSize
            setPadding((6 * density).toInt(), 0, (6 * density).toInt(), 0)
            contentDescription = "贴边收起"
            setOnClickListener {
                collapseToSide(DockSide.LEFT)
            }
        }

        val header = TextView(context).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11.5f)
            setTypeface(Typeface.DEFAULT_BOLD)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.CENTER
            text = "OKayLyric"
        }

        val backButton = TextView(context).apply {
            text = "↗"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 13f)
            setTypeface(Typeface.DEFAULT_BOLD)
            gravity = Gravity.CENTER
            minWidth = actionSize
            minHeight = actionSize
            setPadding((6 * density).toInt(), 0, (6 * density).toInt(), 0)
            contentDescription = "返回应用"
            setOnClickListener {
                launchMainApp()
            }
        }

        val topRow = LinearLayout(context).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            addView(
                dockButton,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                )
            )
            addView(
                header,
                LinearLayout.LayoutParams(0, LinearLayout.LayoutParams.WRAP_CONTENT, 1f).apply {
                    marginStart = (4 * density).toInt()
                    marginEnd = (4 * density).toInt()
                }
            )
            addView(
                backButton,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.WRAP_CONTENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                )
            )
        }

        val prevLine = TextView(context).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.CENTER_HORIZONTAL
            visibility = View.GONE
        }

        val mainLine = TextView(context).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 17f)
            setTypeface(Typeface.DEFAULT_BOLD)
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.CENTER_HORIZONTAL
            text = lastCurrentLine
        }

        val transLine = TextView(context).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
            maxLines = 2
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.CENTER_HORIZONTAL
            visibility = View.GONE
        }

        val nextLine = TextView(context).apply {
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 12.5f)
            maxLines = 1
            ellipsize = TextUtils.TruncateAt.END
            gravity = Gravity.CENTER_HORIZONTAL
            visibility = View.GONE
        }

        val box = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER_HORIZONTAL
            setPadding(padH, padV, padH, padV)
            addView(
                topRow,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                )
            )
            addView(
                prevLine,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { topMargin = (2 * density).toInt() }
            )
            addView(
                mainLine,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { topMargin = (3 * density).toInt() }
            )
            addView(
                transLine,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { topMargin = (2 * density).toInt() }
            )
            addView(
                nextLine,
                LinearLayout.LayoutParams(
                    LinearLayout.LayoutParams.MATCH_PARENT,
                    LinearLayout.LayoutParams.WRAP_CONTENT
                ).apply { topMargin = (2 * density).toInt() }
            )
        }

        val pillGlyph = TextView(context).apply {
            text = "♪"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 15f)
            setTypeface(Typeface.DEFAULT_BOLD)
            gravity = Gravity.CENTER
        }
        val pillArrow = TextView(context).apply {
            text = "‹"
            setTextSize(TypedValue.COMPLEX_UNIT_SP, 11f)
            gravity = Gravity.CENTER
        }
        val pill = LinearLayout(context).apply {
            orientation = LinearLayout.VERTICAL
            gravity = Gravity.CENTER
            visibility = View.GONE
            setPadding((6 * density).toInt(), (8 * density).toInt(), (6 * density).toInt(), (8 * density).toInt())
            addView(pillGlyph)
            addView(pillArrow)
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                addOnLayoutChangeListener { v, _, _, _, _, _, _, _, _ ->
                    if (v.width > 0 && v.height > 0) {
                        v.systemGestureExclusionRects = listOf(Rect(0, 0, v.width, v.height))
                    }
                }
            }
        }

        val frame = FrameLayout(context).apply {
            addView(
                box,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.WRAP_CONTENT
                )
            )
            addView(
                pill,
                FrameLayout.LayoutParams(
                    (36 * density).toInt(),
                    (58 * density).toInt()
                )
            )
        }

        val params = WindowManager.LayoutParams(
            expandedWidth,
            WindowManager.LayoutParams.WRAP_CONTENT,
            WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
            buildFlags(clickThroughEnabled, collapsed = false),
            PixelFormat.TRANSLUCENT
        ).apply {
            gravity = Gravity.TOP or Gravity.START
            x = expandedX
            y = expandedY
        }

        attachExpandedTouchListener(box, params, density)
        attachCollapsedTouchListener(pill, params, density)

        try {
            windowManager.addView(frame, params)
            rootFrame = frame
            expandedBox = box
            headerBar = topRow
            dockBtn = dockButton
            headerView = header
            returnBtn = backButton
            prevLineView = prevLine
            mainLineView = mainLine
            transLineView = transLine
            nextLineView = nextLine
            collapsedPill = pill
            collapsedGlyph = pillGlyph
            collapsedArrow = pillArrow
            layoutParams = params
            isShown = true
            applyVisualStyle()
            refreshTexts()
            return true
        } catch (ex: Exception) {
            return false
        }
    }

    @SuppressLint("ClickableViewAccessibility")
    private fun attachExpandedTouchListener(
        box: LinearLayout,
        params: WindowManager.LayoutParams,
        density: Float
    ) {
        var initialX = 0
        var initialY = 0
        var downRawX = 0f
        var downRawY = 0f
        val tapSlop = 8f * density

        box.setOnTouchListener { _, event ->
            if (clickThrough || isCollapsed) return@setOnTouchListener false
            val dm = context.resources.displayMetrics
            val screenW = dm.widthPixels
            val screenH = dm.heightPixels
            when (event.action) {
                MotionEvent.ACTION_DOWN -> {
                    initialX = params.x
                    initialY = params.y
                    downRawX = event.rawX
                    downRawY = event.rawY
                    true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dx = (event.rawX - downRawX).toInt()
                    val dy = (event.rawY - downRawY).toInt()
                    params.x = initialX + dx
                    params.y = (initialY + dy).coerceIn(
                        (24 * density).toInt(),
                        (screenH - (96 * density).toInt()).coerceAtLeast((24 * density).toInt())
                    )
                    updateWindowLayoutSafe()
                    true
                }
                MotionEvent.ACTION_UP -> {
                    val dist = hypot(
                        (event.rawX - downRawX).toDouble(),
                        (event.rawY - downRawY).toDouble()
                    ).toFloat()
                    if (dist < tapSlop) {
                        // 展开态轻点直接回到 OKayLyric 主界面，与拖动和贴边收起零冲突
                        launchMainApp()
                        return@setOnTouchListener true
                    }

                    val pushThreshold = (expandedWidth * 0.22f).toInt()
                    val leftEdgeZone = screenW * 0.11f
                    val rightEdgeZone = screenW * 0.89f
                    if (params.x < -pushThreshold || event.rawX <= leftEdgeZone) {
                        expandedY = params.y
                        collapseToSide(DockSide.LEFT)
                    } else if (params.x + expandedWidth > screenW + pushThreshold || event.rawX >= rightEdgeZone) {
                        expandedY = params.y
                        collapseToSide(DockSide.RIGHT)
                    } else {
                        val margin = (8 * density).toInt()
                        params.x = params.x.coerceIn(margin, (screenW - expandedWidth - margin).coerceAtLeast(margin))
                        expandedX = params.x
                        expandedY = params.y
                        updateWindowLayoutSafe()
                    }
                    true
                }
                MotionEvent.ACTION_CANCEL -> {
                    val margin = (8 * density).toInt()
                    params.x = params.x.coerceIn(margin, (screenW - expandedWidth - margin).coerceAtLeast(margin))
                    expandedX = params.x
                    expandedY = params.y
                    updateWindowLayoutSafe()
                    true
                }
                else -> false
            }
        }
    }

    @SuppressLint("ClickableViewAccessibility")
    private fun attachCollapsedTouchListener(
        pill: LinearLayout,
        params: WindowManager.LayoutParams,
        density: Float
    ) {
        var initialY = 0
        var downRawX = 0f
        var downRawY = 0f
        val tapSlop = 8f * density
        val pullOutThreshold = 26f * density

        pill.setOnTouchListener { _, event ->
            if (!isCollapsed) return@setOnTouchListener false
            val dm = context.resources.displayMetrics
            val screenH = dm.heightPixels
            when (event.action) {
                MotionEvent.ACTION_DOWN -> {
                    initialY = params.y
                    downRawX = event.rawX
                    downRawY = event.rawY
                    true
                }
                MotionEvent.ACTION_MOVE -> {
                    val dy = (event.rawY - downRawY).toInt()
                    params.y = (initialY + dy).coerceIn(
                        (36 * density).toInt(),
                        (screenH - (96 * density).toInt()).coerceAtLeast((36 * density).toInt())
                    )
                    expandedY = params.y
                    updateWindowLayoutSafe()
                    true
                }
                MotionEvent.ACTION_UP -> {
                    val dx = event.rawX - downRawX
                    val dist = hypot(dx.toDouble(), (event.rawY - downRawY).toDouble()).toFloat()
                    val pulledInward = when (dockSide) {
                        DockSide.LEFT -> dx > pullOutThreshold
                        DockSide.RIGHT -> dx < -pullOutThreshold
                    }
                    if (dist < tapSlop || pulledInward) {
                        expandFromSide()
                    }
                    true
                }
                else -> false
            }
        }
    }

    private fun collapseToSide(side: DockSide) {
        val params = layoutParams ?: return
        val dm = context.resources.displayMetrics
        val density = dm.density
        val pillW = (36 * density).toInt()
        val pillH = (58 * density).toInt()

        isCollapsed = true
        dockSide = side
        expandedBox?.visibility = View.GONE
        collapsedPill?.visibility = View.VISIBLE
        collapsedArrow?.text = if (side == DockSide.LEFT) "›" else "‹"

        params.width = pillW
        params.height = pillH
        params.x = if (side == DockSide.LEFT) 0 else (dm.widthPixels - pillW).coerceAtLeast(0)
        params.y = expandedY.coerceIn(
            (36 * density).toInt(),
            (dm.heightPixels - pillH - (36 * density).toInt()).coerceAtLeast((36 * density).toInt())
        )
        params.flags = buildFlags(passThrough = false, collapsed = true)
        applyVisualStyle()
        updateWindowLayoutSafe()
    }

    private fun expandFromSide() {
        val params = layoutParams ?: return
        val dm = context.resources.displayMetrics
        val density = dm.density
        val screenW = dm.widthPixels

        isCollapsed = false
        collapsedPill?.visibility = View.GONE
        expandedBox?.visibility = View.VISIBLE

        expandedWidth = (screenW * 0.90f).toInt()
        expandedX = ((screenW - expandedWidth) / 2).coerceAtLeast(0)
        params.width = expandedWidth
        params.height = WindowManager.LayoutParams.WRAP_CONTENT
        params.x = expandedX
        params.y = expandedY.coerceIn(
            (28 * density).toInt(),
            (dm.heightPixels - (120 * density).toInt()).coerceAtLeast((28 * density).toInt())
        )
        params.flags = buildFlags(clickThrough, collapsed = false)
        applyVisualStyle()
        updateWindowLayoutSafe()
    }

    private fun launchMainApp() {
        try {
            val intent = context.packageManager.getLaunchIntentForPackage(context.packageName)
            if (intent != null) {
                intent.addFlags(
                    Intent.FLAG_ACTIVITY_NEW_TASK or
                        Intent.FLAG_ACTIVITY_SINGLE_TOP or
                        Intent.FLAG_ACTIVITY_REORDER_TO_FRONT
                )
                context.startActivity(intent)
            }
        } catch (ex: Exception) {
            // 忽略后台拉起受限异常
        }
    }

    fun hide() {
        val frame = rootFrame ?: return
        if (isShown) {
            try {
                windowManager.removeView(frame)
            } catch (ex: Exception) {
                // 忽略重复移除
            }
        }
        rootFrame = null
        expandedBox = null
        headerBar = null
        dockBtn = null
        headerView = null
        returnBtn = null
        prevLineView = null
        mainLineView = null
        transLineView = null
        nextLineView = null
        collapsedPill = null
        collapsedGlyph = null
        collapsedArrow = null
        layoutParams = null
        isShown = false
        isCollapsed = false
    }

    fun updateLyric(
        title: String,
        artist: String,
        prevLine: String,
        currentLine: String,
        nextLine: String,
        translation: String,
        layout: String,
        opacityPct: Int,
        theme: String
    ) {
        lastTitle = title
        lastArtist = artist
        lastPrevLine = prevLine
        lastCurrentLine = currentLine.ifEmpty { "等待播放音乐" }
        lastNextLine = nextLine
        lastTranslation = translation
        val styleChanged =
            currentLayout != layout || currentOpacityPct != opacityPct || currentTheme != theme
        currentLayout = layout
        currentOpacityPct = opacityPct.coerceIn(0, 100)
        currentTheme = theme

        if (!isShown) return
        if (styleChanged) {
            applyVisualStyle()
        }
        refreshTexts()
    }

    private fun refreshTexts() {
        val trackText = if (lastTitle.isNotEmpty() && lastArtist.isNotEmpty()) {
            "$lastTitle - $lastArtist"
        } else if (lastTitle.isNotEmpty()) {
            lastTitle
        } else {
            "OKayLyric"
        }
        headerView?.text = trackText
        mainLineView?.text = lastCurrentLine

        val pureTransparent = currentOpacityPct == 0
        headerBar?.visibility = if (pureTransparent && clickThrough) View.GONE else View.VISIBLE

        when (currentLayout) {
            "single" -> {
                prevLineView?.visibility = View.GONE
                transLineView?.visibility = View.GONE
                nextLineView?.visibility = View.GONE
            }
            "compact" -> {
                prevLineView?.visibility = View.GONE
                nextLineView?.visibility = View.GONE
                val secondary = lastTranslation.ifEmpty { lastNextLine }
                if (secondary.isNotEmpty()) {
                    transLineView?.text = secondary
                    transLineView?.visibility = View.VISIBLE
                } else {
                    transLineView?.visibility = View.GONE
                }
            }
            else -> {
                if (lastPrevLine.isNotEmpty()) {
                    prevLineView?.text = lastPrevLine
                    prevLineView?.visibility = View.VISIBLE
                } else {
                    prevLineView?.visibility = View.GONE
                }
                if (lastTranslation.isNotEmpty()) {
                    transLineView?.text = lastTranslation
                    transLineView?.visibility = View.VISIBLE
                } else {
                    transLineView?.visibility = View.GONE
                }
                if (lastNextLine.isNotEmpty()) {
                    nextLineView?.text = lastNextLine
                    nextLineView?.visibility = View.VISIBLE
                } else {
                    nextLineView?.visibility = View.GONE
                }
            }
        }
    }

    private fun applyVisualStyle() {
        val density = context.resources.displayMetrics.density
        val isLight = currentTheme == "frost-light"
        val bgAlpha = if (currentOpacityPct == 0) 0 else ((currentOpacityPct / 100f) * 232f).toInt().coerceIn(0, 240)
        val borderAlpha = if (currentOpacityPct == 0) 0 else ((currentOpacityPct / 100f) * 48f).toInt().coerceIn(0, 64)
        val pureTransparent = currentOpacityPct <= 12

        val cardBg = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = 18f * density
            if (bgAlpha == 0) {
                setColor(Color.TRANSPARENT)
            } else if (isLight) {
                setColor(Color.argb(bgAlpha, 246, 245, 250))
                setStroke((1 * density).toInt().coerceAtLeast(1), Color.argb(borderAlpha, 22, 20, 29))
            } else {
                setColor(Color.argb(bgAlpha, 24, 17, 34))
                setStroke((1 * density).toInt().coerceAtLeast(1), Color.argb(borderAlpha, 255, 255, 255))
            }
        }
        expandedBox?.background = cardBg

        val primaryColor = if (isLight && !pureTransparent) Color.rgb(22, 20, 29) else Color.WHITE
        val secondaryColor = if (isLight && !pureTransparent) Color.argb(168, 22, 20, 29) else Color.argb(204, 255, 255, 255)
        val mutedColor = if (isLight && !pureTransparent) Color.argb(115, 22, 20, 29) else Color.argb(145, 255, 255, 255)
        val headerAlpha = if (pureTransparent) 165 else 255
        val headerColor = Color.argb(
            (Color.alpha(secondaryColor) * headerAlpha) / 255,
            Color.red(secondaryColor),
            Color.green(secondaryColor),
            Color.blue(secondaryColor)
        )

        val shadowRadius = if (pureTransparent) 5f * density else if (isLight) 0f else 2f * density
        val shadowDy = if (pureTransparent) 1.5f * density else 1f * density
        val shadowColor = if (pureTransparent) Color.argb(235, 0, 0, 0) else Color.argb(140, 0, 0, 0)

        headerView?.setTextColor(headerColor)
        dockBtn?.setTextColor(headerColor)
        returnBtn?.setTextColor(headerColor)
        mainLineView?.setTextColor(primaryColor)
        transLineView?.setTextColor(secondaryColor)
        prevLineView?.setTextColor(mutedColor)
        nextLineView?.setTextColor(mutedColor)

        listOf(dockBtn, headerView, returnBtn, mainLineView, transLineView, prevLineView, nextLineView).forEach { tv ->
            tv?.setShadowLayer(shadowRadius, 0f, shadowDy, shadowColor)
        }

        // 侧边贴边小浮标始终保持清晰可见的 iOS 磨砂半圆胶囊
        val r = 18f * density
        val radii = if (dockSide == DockSide.LEFT) {
            floatArrayOf(0f, 0f, r, r, r, r, 0f, 0f)
        } else {
            floatArrayOf(r, r, 0f, 0f, 0f, 0f, r, r)
        }
        val pillBg = GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadii = radii
            if (isLight) {
                setColor(Color.argb(226, 246, 245, 250))
                setStroke((1 * density).toInt().coerceAtLeast(1), Color.argb(46, 22, 20, 29))
            } else {
                setColor(Color.argb(220, 28, 18, 40))
                setStroke((1 * density).toInt().coerceAtLeast(1), Color.argb(56, 255, 255, 255))
            }
        }
        collapsedPill?.background = pillBg
        val accentColor = if (isLight) Color.rgb(217, 70, 100) else Color.rgb(229, 99, 125)
        collapsedGlyph?.setTextColor(accentColor)
        collapsedArrow?.setTextColor(if (isLight) Color.argb(160, 22, 20, 29) else Color.argb(180, 255, 255, 255))
    }

    private fun updateFlags() {
        val params = layoutParams ?: return
        params.flags = buildFlags(clickThrough, isCollapsed)
        updateWindowLayoutSafe()
    }

    private fun updateWindowLayoutSafe() {
        val frame = rootFrame ?: return
        val params = layoutParams ?: return
        try {
            windowManager.updateViewLayout(frame, params)
        } catch (ex: Exception) {
            // 忽略窗口更新竞态
        }
    }

    private fun buildFlags(passThrough: Boolean, collapsed: Boolean): Int {
        var flags = WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE or
            WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN or
            WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS
        if (passThrough && !collapsed) {
            flags = flags or WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
        }
        return flags
    }
}
