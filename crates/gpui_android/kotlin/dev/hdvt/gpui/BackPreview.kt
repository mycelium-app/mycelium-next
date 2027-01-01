package dev.hdvt.gpui

import android.animation.ValueAnimator
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Outline
import android.os.Handler
import android.os.Looper
import android.view.PixelCopy
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewOutlineProvider
import android.view.animation.PathInterpolator
import android.widget.FrameLayout
import android.widget.ImageView
import androidx.activity.BackEventCompat
import androidx.activity.OnBackPressedCallback
import androidx.core.animation.doOnEnd

private const val SMALLEST = 0.9f
private const val DARKEST = 0.4f
private const val MILLISECONDS = 200L

/**
 * Android's back. GPUI cannot draw a page smaller, so a picture of the page that leaves does it
 * over the surface, where GPUI draws the page behind. Android tells how the gesture goes from
 * API 34 on. Before that, and without animations, GPUI hears only that it happened.
 */
internal class BackPreview(
    private val activity: GpuiActivity,
    private val surface: SurfaceView,
) : OnBackPressedCallback(true) {
    private enum class State { PICTURED, ASKED, SHOWN, RETURNS }

    private inner class Gesture(val isFromLeft: Boolean) {
        var state = State.PICTURED
        var hasGone = false
        var progress = 0f
        val picture = ImageView(activity).apply {
            clipToOutline = true
            elevation = dp(16)
            outlineProvider = object : ViewOutlineProvider() {
                override fun getOutline(view: View, outline: Outline) =
                    outline.setRoundRect(0, 0, view.width, view.height, dp(28) * progress)
            }
        }
        val layer = FrameLayout(activity).apply {
            importantForAccessibility = View.IMPORTANT_FOR_ACCESSIBILITY_NO_HIDE_DESCENDANTS
            addView(picture, MATCH_PARENT, MATCH_PARENT)
        }
        var moving: ValueAnimator? = null

        fun place(at: Float) {
            progress = at
            val scale = 1 - (1 - SMALLEST) * at
            picture.scaleX = scale
            picture.scaleY = scale
            picture.translationX = side() * (surface.width * (1 - SMALLEST) / 2 - dp(8)) * at
            picture.invalidateOutline()
            layer.setBackgroundColor(Color.argb(DARKEST * at, 0f, 0f, 0f))
        }

        fun side() = if (isFromLeft) 1 else -1
    }

    private var gesture: Gesture? = null
    private val easing = PathInterpolator(0.1f, 0.1f, 0f, 1f)

    override fun handleOnBackStarted(backEvent: BackEventCompat) {
        val returning = gesture?.takeIf { it.state == State.RETURNS }
        if (returning != null) {
            returning.moving?.removeAllListeners()
            returning.moving?.cancel()
            returning.state = State.SHOWN
            return
        }

        removePicture()
        if (!ValueAnimator.areAnimatorsEnabled() || !activity.canBePictured || surface.width == 0) {
            return
        }

        val begun = Gesture(backEvent.swipeEdge == BackEventCompat.EDGE_LEFT)
        gesture = begun
        val picture = Bitmap.createBitmap(surface.width, surface.height, Bitmap.Config.ARGB_8888)
        PixelCopy.request(surface, picture, { result ->
            if (result == PixelCopy.SUCCESS && gesture == begun) {
                begun.picture.setImageBitmap(picture)
                activity.addContentView(
                    begun.layer,
                    FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT),
                )
                begun.state = State.ASKED
                activity.backStarted(begun.isFromLeft)
            }
        }, Handler(Looper.getMainLooper()))
    }

    override fun handleOnBackProgressed(backEvent: BackEventCompat) {
        val gesture = gesture ?: return
        if (gesture.state == State.SHOWN) {
            gesture.place(easing.getInterpolation(backEvent.progress))
        }
    }

    override fun handleOnBackPressed() {
        activity.backEnded(true)
        val gesture = gesture ?: return
        gesture.hasGone = true
        when (gesture.state) {
            State.PICTURED -> this.gesture = null
            State.ASKED, State.RETURNS -> {}
            State.SHOWN -> slideOut(gesture)
        }
    }

    override fun handleOnBackCancelled() {
        val gesture = gesture ?: return activity.backEnded(false)
        when (gesture.state) {
            State.PICTURED -> this.gesture = null
            State.ASKED, State.RETURNS -> activity.backEnded(false)
            State.SHOWN -> {
                gesture.state = State.RETURNS
                gesture.moving = ValueAnimator.ofFloat(gesture.progress, 0f).apply {
                    duration = MILLISECONDS
                    addUpdateListener { gesture.place(it.animatedValue as Float) }
                    doOnEnd { activity.backEnded(false) }
                    start()
                }
            }
        }
    }

    /** GPUI's answer: whether it draws the page behind now, or the picture is not needed any more. */
    fun answer(isBehindDrawn: Boolean) {
        val gesture = gesture ?: return
        if (!isBehindDrawn) {
            this.gesture = null
            fadeOut(gesture)
            return
        }

        gesture.state = State.SHOWN
        if (gesture.hasGone) {
            slideOut(gesture)
        }
    }

    private fun slideOut(gesture: Gesture) {
        this.gesture = null
        gesture.picture.animate()
            .translationXBy(gesture.side() * surface.width.toFloat())
            .alpha(0f)
            .setDuration(MILLISECONDS)
        gesture.layer.background?.let { dark ->
            ValueAnimator.ofInt(255, 0).apply {
                duration = MILLISECONDS
                addUpdateListener { dark.alpha = it.animatedValue as Int }
                doOnEnd { activity.removeContent(gesture.layer) }
                start()
            }
        } ?: activity.removeContent(gesture.layer)
    }

    /** GPUI needs a moment until the page is on the screen again. */
    private fun fadeOut(gesture: Gesture) {
        gesture.layer.animate()
            .alpha(0f)
            .setStartDelay(50)
            .setDuration(50)
            .withEndAction { activity.removeContent(gesture.layer) }
    }

    private fun removePicture() {
        gesture?.let { activity.removeContent(it.layer) }
        gesture = null
    }

    private fun dp(size: Int) = size * activity.resources.displayMetrics.density
}
