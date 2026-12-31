package mycelium.chats

import android.app.Application
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import androidx.core.content.ContextCompat

class ChatsApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        val system = System(this)
        Native.start(this, system, filesDir.path)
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
}
