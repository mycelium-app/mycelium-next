package mycelium.chats

import android.app.KeyguardManager
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.os.Build
import androidx.core.app.NotificationManagerCompat

/** Allow and Deny in a notification. */
class AnswerReceiver : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val chat = intent.getStringExtra(CHAT) ?: return
        val title = intent.getStringExtra(TITLE) ?: return
        val question = intent.getStringExtra(QUESTION) ?: return

        if (isLockedOnOldAndroid(context)) {
            val open = Intent(context, MainActivity::class.java)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                .putExtra(MainActivity.CHAT, chat)
            context.startActivity(open)
            return
        }

        NotificationManagerCompat.from(context).activeNotifications
            .filter { it.tag == chat }
            .forEach { NotificationManagerCompat.from(context).cancel(it.tag, it.id) }
        Native.answer(chat, title, question, intent.action == ALLOW)
    }

    /** Before Android 12 the system does not ask for the unlock itself. */
    private fun isLockedOnOldAndroid(context: Context) =
        Build.VERSION.SDK_INT < 31 &&
            context.getSystemService(KeyguardManager::class.java).isDeviceLocked

    companion object {
        const val ALLOW = "allow"
        const val DENY = "deny"
        const val CHAT = "chat"
        const val TITLE = "title"
        const val QUESTION = "question"
    }
}
