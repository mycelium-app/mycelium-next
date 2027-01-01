package dev.hdvt.gpui

import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.ImageDecoder
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.provider.OpenableColumns
import android.util.Log
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityManager
import android.view.inputmethod.EditorInfo
import androidx.activity.result.PickVisualMediaRequest
import androidx.activity.result.contract.ActivityResultContracts
import androidx.activity.result.contract.ActivityResultContracts.CreateDocument
import androidx.activity.result.contract.ActivityResultContracts.PickVisualMedia
import androidx.core.view.WindowCompat
import com.google.androidgamesdk.GameActivity
import java.io.File
import java.io.IOException
import java.util.UUID
import java.util.concurrent.ConcurrentHashMap
import kotlin.concurrent.thread

private val READABLE = setOf("image/png", "image/gif", "image/webp")

/**
 * The activity a gpui_android app extends. It lays the window out edge to edge, so the native
 * surface covers the whole screen and the system bars, the display cutout and the keyboard are
 * reported as insets (`Window::insets()` in GPUI) that the app keeps its content out of.
 * Without this the surface would already exclude the bars and the insets would count twice.
 *
 * Add `crates/gpui_platform_android/kotlin` to the app module's Kotlin sources.
 */
@Suppress("DEPRECATION") // bar colors have no replacement before API 35
open class GpuiActivity : GameActivity() {
    private lateinit var back: BackPreview

    private val picker =
        registerForActivityResult(ActivityResultContracts.PickMultipleVisualMedia()) { images ->
            thread { picked(copies(images)) }
        }

    /** The native side calls it. The copies of what the person picks go to `picked`. */
    fun pickImages() = runOnUiThread {
        picker.launch(PickVisualMediaRequest(PickVisualMedia.ImageOnly))
    }

    private external fun picked(paths: Array<String>?)

    /** Null if one of them cannot be read. */
    private fun copies(images: List<Uri>): Array<String>? {
        val folder = File(cacheDir, "picked")
        folder.deleteRecursively()
        return try {
            images.mapIndexed { index, image ->
                copy(image, File(folder, "$index")).path
            }.toTypedArray()
        } catch (error: IOException) {
            Log.w("gpui", "an image cannot be read", error)
            null
        } catch (error: SecurityException) {
            Log.w("gpui", "an image cannot be read", error)
            null
        }
    }

    /** Photos become a JPEG that is upright: not every program reads their format or how they are turned. */
    private fun copy(image: Uri, folder: File): File {
        folder.mkdirs()
        val file = File(folder, File(nameOf(image)).name)
        if (Build.VERSION.SDK_INT >= 28 && contentResolver.getType(image) !in READABLE) {
            val decoded = ImageDecoder.decodeBitmap(
                ImageDecoder.createSource(contentResolver, image)
            ) { decoder, _, _ -> decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE }
            val converted = File(folder, file.nameWithoutExtension + ".jpg")
            converted.outputStream().use { decoded.compress(Bitmap.CompressFormat.JPEG, 92, it) }
            return converted
        }

        val from = contentResolver.openInputStream(image) ?: throw IOException("no content")
        from.use { source -> file.outputStream().use(source::copyTo) }
        return file
    }

    private fun nameOf(image: Uri): String {
        val columns = arrayOf(OpenableColumns.DISPLAY_NAME)
        val name = contentResolver.query(image, columns, null, null, null)?.use { found ->
            if (found.moveToFirst()) found.getString(0) else null
        }
        return name?.takeIf { it.isNotBlank() } ?: "image"
    }

    /** What the app writes, by its path, and the document that the person chose for it. */
    private val saving = ConcurrentHashMap<String, Uri>()

    private var nameToSave = ""

    private val saver =
        registerForActivityResult(CreateDocument("application/octet-stream")) { document ->
            savesTo(document?.let { standIn(it) })
        }

    /** The native side calls it. Where the app writes the file goes to `savesTo`. */
    fun pickNewDocument(name: String) = runOnUiThread {
        nameToSave = File(name).name
        saver.launch(nameToSave)
    }

    private external fun savesTo(path: String?)

    private fun standIn(document: Uri): String {
        val folder = File(cacheDir, "saving/${UUID.randomUUID()}")
        folder.mkdirs()
        val path = File(folder, nameToSave.ifBlank { "file" }).path
        saving[path] = document
        return path
    }

    /** Copies what the app wrote into the document. Returns whether all of it arrived. */
    fun finishSaving(path: String): Boolean {
        val document = saving[path] ?: return false
        val file = File(path)
        return try {
            val to = contentResolver.openOutputStream(document, "wt")
                ?: throw IOException("no content")
            to.use { target -> file.inputStream().use { it.copyTo(target) } }
            saving.remove(path)
            file.parentFile?.deleteRecursively()
            true
        } catch (error: IOException) {
            Log.w("gpui", "a file cannot be saved", error)
            false
        } catch (error: SecurityException) {
            Log.w("gpui", "a file cannot be saved", error)
            false
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        mSurfaceView.defaultFocusHighlightEnabled = false
        dropLateAccessibilityEvents()
        back = BackPreview(this, mSurfaceView)
        onBackPressedDispatcher.addCallback(this, back)
    }

    /** Whether a picture of GPUI's surface shows all that the person sees. */
    internal open val canBePictured = true

    external fun backStarted(isFromLeft: Boolean)

    external fun backEnded(isCommitted: Boolean)

    /** The native side calls it when back starts, and once more when it was cancelled. */
    fun answerBack(isBehindDrawn: Boolean) = runOnUiThread { back.answer(isBehindDrawn) }

    internal fun removeContent(view: View) {
        (view.parent as? ViewGroup)?.removeView(view)
    }

    /**
     * `GameTextInput`, which has a connection only while a field is open, takes Enter of a real
     * keyboard for "done" twice: as it goes down, and up.
     */
    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val isEnter = event.keyCode == KeyEvent.KEYCODE_ENTER ||
            event.keyCode == KeyEvent.KEYCODE_NUMPAD_ENTER
        val isRepeated = isEnter && event.action == KeyEvent.ACTION_UP &&
            mSurfaceView.onCreateInputConnection(EditorInfo()) != null
        return isRepeated || super.dispatchKeyEvent(event)
    }

    override fun onSetUpWindow() {
        super.onSetUpWindow()
        WindowCompat.setDecorFitsSystemWindows(window, false)
        window.statusBarColor = Color.TRANSPARENT
        window.navigationBarColor = Color.TRANSPARENT
        showBarIconsFor(resources.configuration)
        if (Build.VERSION.SDK_INT >= 29) {
            // Keep the bars transparent in gesture and three-button navigation alike.
            window.isNavigationBarContrastEnforced = false
        }
        if (Build.VERSION.SDK_INT >= 28) {
            // Draw into the cutout in landscape too; the cutout inset says where it is.
            window.attributes.layoutInDisplayCutoutMode =
                WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
        }
    }

    override fun onConfigurationChanged(newConfig: Configuration) {
        super.onConfigurationChanged(newConfig)
        showBarIconsFor(newConfig)
    }

    /** AccessKit's events may come after the last service has gone, which Android answers by throwing. */
    private fun dropLateAccessibilityEvents() {
        val manager = getSystemService(AccessibilityManager::class.java)
        val around = mSurfaceView.parent as View
        around.accessibilityDelegate = object : View.AccessibilityDelegate() {
            override fun onRequestSendAccessibilityEvent(
                host: ViewGroup,
                child: View,
                event: AccessibilityEvent,
            ) = manager.isEnabled && super.onRequestSendAccessibilityEvent(host, child, event)
        }
    }

    private fun showBarIconsFor(configuration: Configuration) {
        val night = configuration.uiMode and Configuration.UI_MODE_NIGHT_MASK
        val isLight = night != Configuration.UI_MODE_NIGHT_YES
        val bars = WindowCompat.getInsetsController(window, window.decorView)
        bars.isAppearanceLightStatusBars = isLight
        bars.isAppearanceLightNavigationBars = isLight
    }
}
