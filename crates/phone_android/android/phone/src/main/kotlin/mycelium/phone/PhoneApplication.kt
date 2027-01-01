package mycelium.phone

import android.app.Application
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import androidx.annotation.DrawableRes
import androidx.core.content.ContextCompat

/** `tag` is the one of the app's chats, and `icon` the one of its notifications. */
abstract class PhoneApplication(
    private val tag: String,
    @param:DrawableRes val icon: Int,
) : Application() {
    override fun onCreate() {
        super.onCreate()
        val system = System(this)
        Native.start(this, system, tag, filesDir.path)
        followLock(system)
        getSystemService(ConnectivityManager::class.java).registerDefaultNetworkCallback(Changes())
    }

    private fun followLock(system: System) {
        val changes = IntentFilter().apply {
            addAction(Intent.ACTION_SCREEN_OFF)
            addAction(Intent.ACTION_SCREEN_ON)
            addAction(Intent.ACTION_USER_PRESENT)
        }
        val follows = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) =
                system.followLock(hasUnlocked = intent.action == Intent.ACTION_USER_PRESENT)
        }
        ContextCompat.registerReceiver(this, follows, changes, ContextCompat.RECEIVER_EXPORTED)
    }

    private class Changes : ConnectivityManager.NetworkCallback() {
        private var last: Any? = null

        override fun onLinkPropertiesChanged(network: Network, properties: LinkProperties) {
            val current = Pair(network, properties.linkAddresses.toSet())
            if (current != last) {
                last = current
                Native.networkChanged()
            }
        }
    }

    companion object {
        fun of(context: Context) = context.applicationContext as PhoneApplication
    }
}
