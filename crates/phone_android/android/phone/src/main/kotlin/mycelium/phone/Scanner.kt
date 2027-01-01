package mycelium.phone

import android.content.res.ColorStateList
import android.graphics.Outline
import android.graphics.drawable.GradientDrawable
import android.graphics.drawable.InsetDrawable
import android.util.Size
import android.view.View
import android.view.ViewGroup
import android.view.ViewOutlineProvider
import android.widget.FrameLayout
import androidx.camera.core.CameraSelector
import androidx.camera.core.ImageAnalysis
import androidx.camera.core.Preview
import androidx.camera.core.resolutionselector.ResolutionSelector
import androidx.camera.core.resolutionselector.ResolutionStrategy
import androidx.camera.lifecycle.ProcessCameraProvider
import androidx.camera.view.PreviewView
import androidx.core.content.ContextCompat
import java.util.concurrent.Executors

/** The picture of the camera, over the window that GPUI draws. */
class Scanner(private val activity: PhoneActivity) {
    private val reading = Executors.newSingleThreadExecutor()
    private var cameras: ProcessCameraProvider? = null
    private var isStarted = false
    private var isClosed = false
    private val view = PreviewView(activity).apply {
        implementationMode = PreviewView.ImplementationMode.COMPATIBLE
        contentDescription = "Camera"
        clipToOutline = true
        outlineProvider = object : ViewOutlineProvider() {
            override fun getOutline(view: View, outline: Outline) =
                outline.setRoundRect(0, 0, view.width, view.height, dp(28))
        }
        visibility = View.INVISIBLE
    }

    init {
        activity.addContentView(view, FrameLayout.LayoutParams(0, 0))
    }

    fun move(left: Int, top: Int, width: Int, height: Int, colour: Int) {
        view.layoutParams = FrameLayout.LayoutParams(width, height).apply {
            leftMargin = left
            topMargin = top
        }
        val line = GradientDrawable().apply {
            cornerRadius = dp(24)
            setStroke(dp(3).toInt(), ColorStateList.valueOf(colour))
        }
        view.foreground =
            InsetDrawable(line, dp(52).toInt(), dp(26).toInt(), dp(52).toInt(), dp(26).toInt())
    }

    /** Call it once the camera is allowed. */
    fun start() {
        if (isStarted) {
            return
        }

        isStarted = true
        val opening = ProcessCameraProvider.getInstance(activity)
        opening.addListener({ show(opening.get()) }, ContextCompat.getMainExecutor(activity))
    }

    fun close() {
        isClosed = true
        cameras?.unbindAll()
        reading.shutdown()
        (view.parent as? ViewGroup)?.removeView(view)
    }

    private fun show(cameras: ProcessCameraProvider) {
        if (isClosed || !cameras.hasCamera(CameraSelector.DEFAULT_BACK_CAMERA)) {
            return
        }

        this.cameras = cameras
        val preview = Preview.Builder().build()
        preview.surfaceProvider = view.surfaceProvider
        val sharp = ResolutionStrategy(
            Size(1280, 720),
            ResolutionStrategy.FALLBACK_RULE_CLOSEST_HIGHER_THEN_LOWER,
        )
        val pictures = ImageAnalysis.Builder()
            .setResolutionSelector(
                ResolutionSelector.Builder().setResolutionStrategy(sharp).build()
            )
            .build()
        pictures.setAnalyzer(reading) { picture ->
            picture.use {
                val brightness = it.planes[0]
                Native.look(brightness.buffer, it.width, it.height, brightness.rowStride)
            }
        }
        cameras.bindToLifecycle(activity, CameraSelector.DEFAULT_BACK_CAMERA, preview, pictures)
        view.visibility = View.VISIBLE
    }

    private fun dp(size: Int) = size * activity.resources.displayMetrics.density
}
