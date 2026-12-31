package mycelium.chats

import android.app.AlarmManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.pm.ServiceInfo
import android.os.Build
import android.os.PowerManager
import android.os.SystemClock
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.app.ServiceCompat
import androidx.core.content.ContextCompat

private const val CONNECTION = "connection"
private const val OF_THE_CONNECTION = 2
private const val LOOK_EVERY_MS = 15 * 60_000L
private const val SIGNS_IN_WITHIN_MS = 10_000L

/** Keeps the app running while it is closed, so that notifications arrive. */
class ConnectionService : Service() {
    override fun onBind(intent: Intent?) = null

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        NotificationManagerCompat.from(this).createNotificationChannel(
            NotificationChannelCompat.Builder(CONNECTION, NotificationManagerCompat.IMPORTANCE_LOW)
                .setName("Connection")
                .setShowBadge(false)
                .build()
        )
        val open = Intent(this, MainActivity::class.java)
        val notification = NotificationCompat.Builder(this, CONNECTION)
            .setSmallIcon(R.drawable.chats)
            .setContentTitle("Connected to your network")
            .setContentIntent(PendingIntent.getActivity(this, 0, open, PendingIntent.FLAG_IMMUTABLE))
            .setOngoing(true)
            .setSilent(true)
            .build()
        val type =
            if (Build.VERSION.SDK_INT >= 34) ServiceInfo.FOREGROUND_SERVICE_TYPE_REMOTE_MESSAGING else 0
        ServiceCompat.startForeground(this, OF_THE_CONNECTION, notification, type)
        AlarmReceiver.set(this)

        return START_STICKY
    }

    companion object {
        /** Starts it if the app is in a network and may stay connected, and stops it otherwise. */
        fun follow(context: Context) {
            val service = Intent(context, ConnectionService::class.java)
            if (Native.hasJoined() && isAllowed(context)) {
                ContextCompat.startForegroundService(context, service)
            } else {
                context.stopService(service)
                AlarmReceiver.cancel(context)
            }
        }

        fun isAllowedInBackground(context: Context) =
            context.getSystemService(PowerManager::class.java)
                .isIgnoringBatteryOptimizations(context.packageName)

        private fun isAllowed(context: Context) =
            NotificationManagerCompat.from(context).areNotificationsEnabled() &&
                isAllowedInBackground(context)
    }
}

class StartReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val isStart = intent.action == Intent.ACTION_BOOT_COMPLETED ||
            intent.action == Intent.ACTION_MY_PACKAGE_REPLACED
        if (isStart) {
            ConnectionService.follow(context)
        }
    }
}

/** Signs in again now and then, because no timer runs while the phone sleeps. */
class AlarmReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        context.getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "chats:signing-in")
            .acquire(SIGNS_IN_WITHIN_MS)
        Native.networkChanged()
        set(context)
    }

    companion object {
        fun set(context: Context) {
            context.getSystemService(AlarmManager::class.java).setAndAllowWhileIdle(
                AlarmManager.ELAPSED_REALTIME_WAKEUP,
                SystemClock.elapsedRealtime() + LOOK_EVERY_MS,
                pending(context),
            )
        }

        fun cancel(context: Context) =
            context.getSystemService(AlarmManager::class.java).cancel(pending(context))

        private fun pending(context: Context) = PendingIntent.getBroadcast(
            context,
            0,
            Intent(context, AlarmReceiver::class.java),
            PendingIntent.FLAG_IMMUTABLE,
        )
    }
}
