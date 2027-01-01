package mycelium.phone

import android.Manifest.permission.CAMERA
import android.Manifest.permission.POST_NOTIFICATIONS
import android.annotation.SuppressLint
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import dev.hdvt.gpui.GpuiActivity

private const val FOR_CAMERA = 1
private const val FOR_NOTIFICATIONS = 2

/** The window of both apps. Each has one of its own, called `MainActivity`. */
abstract class PhoneActivity : GpuiActivity() {
    private var scanner: Scanner? = null
    private var isCameraRefused = false
    private var couldExplain = false

    /** Lets other machines on the same Wi-Fi be found. */
    private val nearby by lazy {
        applicationContext.getSystemService(WifiManager::class.java)
            .createMulticastLock("phone:nearby")
            .apply { setReferenceCounted(false) }
    }

    /** The camera lies over the surface. */
    override val canBePictured get() = scanner == null

    override fun onCreate(savedInstanceState: Bundle?) {
        Native.leaveContextToWindow()
        current = this
        tellAllowed()
        super.onCreate(savedInstanceState)
        if (savedInstanceState == null) {
            openChatOf(intent)
        }
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        openChatOf(intent)
    }

    override fun onResume() {
        super.onResume()
        nearby.acquire()
        Native.setInFront(true)
        tellAllowed()
        ConnectionService.follow(this)
    }

    override fun onPause() {
        Native.setInFront(false)
        nearby.release()
        super.onPause()
    }

    override fun onDestroy() {
        hideCamera()
        if (current == this) {
            current = null
        }
        super.onDestroy()
    }

    override fun onRequestPermissionsResult(
        requestCode: Int,
        permissions: Array<out String>,
        grantResults: IntArray,
    ) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        val isGranted = grantResults.firstOrNull() == PackageManager.PERMISSION_GRANTED
        if (requestCode == FOR_CAMERA) {
            isCameraRefused = !isGranted
            startCamera()
        }

        if (requestCode == FOR_NOTIFICATIONS && !isGranted && wasNotAsked()) {
            openNotificationSettings()
        }

        tellAllowed()
    }

    fun askForCamera() = requestPermissions(arrayOf(CAMERA), FOR_CAMERA)

    fun askForNotifications() {
        if (Build.VERSION.SDK_INT >= 33 && !isGranted(POST_NOTIFICATIONS)) {
            couldExplain = shouldShowRequestPermissionRationale(POST_NOTIFICATIONS)
            requestPermissions(arrayOf(POST_NOTIFICATIONS), FOR_NOTIFICATIONS)
        } else {
            openNotificationSettings()
        }
    }

    @SuppressLint("BatteryLife") // the app is for messages, and has no push service
    fun askForBackground() = startActivity(
        Intent(
            Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS,
            Uri.fromParts("package", packageName, null),
        )
    )

    fun showCamera(left: Int, top: Int, width: Int, height: Int, colour: Int) {
        val shown = scanner ?: Scanner(this).also { scanner = it }
        shown.move(left, top, width, height, colour)
        startCamera()
    }

    fun hideCamera() {
        scanner?.close()
        scanner = null
    }

    private fun startCamera() {
        if (isGranted(CAMERA)) {
            scanner?.start()
        }
    }

    /** Android asks no more after two refusals, and answers at once. */
    private fun wasNotAsked() =
        !couldExplain && !shouldShowRequestPermissionRationale(POST_NOTIFICATIONS)

    private fun openNotificationSettings() = startActivity(
        Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
            .putExtra(Settings.EXTRA_APP_PACKAGE, packageName)
    )

    private fun isGranted(permission: String) =
        ContextCompat.checkSelfPermission(this, permission) == PackageManager.PERMISSION_GRANTED

    private fun tellAllowed() = Native.setAllowed(
        isCameraRefused,
        NotificationManagerCompat.from(this).areNotificationsEnabled(),
        ConnectionService.isAllowedInBackground(this),
    )

    private fun openChatOf(intent: Intent) {
        intent.getStringExtra(CHAT)?.let(Native::open)
    }

    companion object {
        const val CHAT = "chat"

        fun intent(context: Context) =
            Intent().setClassName(context, "${context.packageName}.MainActivity")

        /** The window that is open, only for the main thread. */
        @SuppressLint("StaticFieldLeak") // cleared in `onDestroy`
        var current: PhoneActivity? = null
            private set
    }
}
