package mycelium.phone

import android.annotation.SuppressLint
import android.app.KeyguardManager
import android.app.Notification
import android.app.PendingIntent
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.ParcelFileDescriptor
import android.os.PowerManager
import android.provider.Settings
import androidx.core.app.NotificationChannelCompat
import androidx.core.app.NotificationCompat
import androidx.core.app.NotificationManagerCompat
import androidx.core.content.ContextCompat
import androidx.core.os.BundleCompat

private const val CHATS = "chats"
private const val OF_A_CHAT = 1
private const val NEEDS_PERSON = "mycelium.chats.NEEDS_PERSON"
private const val WHOLE = "mycelium.chats.WHOLE"
private const val AWAKE_AT_MOST_MS = 60_000L

/** What `src/system.rs` asks of Android. */
@SuppressLint("MissingPermission") // `show` asks whether notifications are allowed
class System(private val context: PhoneApplication) {
    private val notifications = NotificationManagerCompat.from(context)
    private val keyguard = context.getSystemService(KeyguardManager::class.java)
    private val awake =
        context.getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "phone:connected")
            .apply { setReferenceCounted(false) }

    init {
        notifications.createNotificationChannel(
            NotificationChannelCompat.Builder(CHATS, NotificationManagerCompat.IMPORTANCE_HIGH)
                .setName(context.applicationInfo.loadLabel(context.packageManager))
                .build()
        )
    }

    private val otherApp = OtherApp(context)

    fun other() = otherApp.presence()

    fun askOther(question: ByteArray, stream: Int): ByteArray? {
        if (stream < 0) {
            return otherApp.ask(question, null)
        }

        return ParcelFileDescriptor.adoptFd(stream).use { otherApp.ask(question, it) }
    }

    fun show(
        chat: String,
        title: String,
        text: String,
        question: String?,
        needsPerson: Boolean,
        sound: Boolean,
    ): Boolean {
        if (!canShow()) {
            return false
        }

        val notification = notification(chat, title, text, needsPerson, !sound)
        if (question != null) {
            notification.addAction(answer(chat, title, question, "Allow", AnswerReceiver.ALLOW))
            notification.addAction(answer(chat, title, question, "Deny", AnswerReceiver.DENY))
        }

        showWhole(chat, notification.build())
        return true
    }

    /**
     * Android may show whole texts on a locked screen, so they are taken off for that time.
     * It says that the person has unlocked the phone before it stops calling it locked.
     */
    fun followLock(hasUnlocked: Boolean) {
        val isHidden = !hasUnlocked && hidesTexts()
        for (shown in notifications.activeNotifications) {
            val isWhole = shown.id == OF_A_CHAT && shown.notification.publicVersion != null
            val other = when {
                isHidden && isWhole -> withoutText(shown.notification)
                isHidden -> null
                else -> whole(shown.notification)
            } ?: continue
            other.flags = other.flags or Notification.FLAG_ONLY_ALERT_ONCE
            notifications.notify(shown.tag, shown.id, other)
        }
    }

    private fun hidesTexts(): Boolean {
        val isOn = context.getSystemService(PowerManager::class.java).isInteractive
        return keyguard.isDeviceLocked || (keyguard.isKeyguardSecure && !isOn)
    }

    fun showNotAnswered(chat: String, title: String, text: String) {
        val isNewerShown = notifications.activeNotifications.any { it.tag == chat }
        if (canShow() && !isNewerShown) {
            val notification = notification(chat, title, text, needsPerson = true, isSilent = false)
            showWhole(chat, notification.build())
        }
    }

    fun withdraw(chat: String) = notifications.cancel(chat, OF_A_CHAT)

    /** Takes off what no longer needs the person. `waiting` has a chat on each line. */
    fun withdrawOthers(waiting: String) {
        val stillWaiting = waiting.lines().toSet()
        notifications.activeNotifications
            .filter { it.notification.extras.getBoolean(NEEDS_PERSON) }
            .mapNotNull { it.tag }
            .filterNot { it in stillWaiting }
            .forEach(::withdraw)
    }

    fun stayAwake(isNeeded: Boolean) {
        if (isNeeded) awake.acquire(AWAKE_AT_MOST_MS) else awake.release()
    }

    fun nameOfPhone(): String =
        Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME) ?: Build.MODEL

    fun showCamera(left: Int, top: Int, width: Int, height: Int, colour: Int) =
        inWindow { it.showCamera(left, top, width, height, colour) }

    fun hideCamera() = inWindow { it.hideCamera() }

    fun askForCamera() = inWindow { it.askForCamera() }

    fun askForNotifications() = inWindow { it.askForNotifications() }

    fun askForBackground() = inWindow { it.askForBackground() }

    fun followConnection() = onMain { ConnectionService.follow(context) }

    private fun inWindow(act: (PhoneActivity) -> Unit) = onMain { PhoneActivity.current?.let(act) }

    private fun onMain(act: () -> Unit) = ContextCompat.getMainExecutor(context).execute(act)

    private fun canShow(): Boolean {
        val channel = notifications.getNotificationChannelCompat(CHATS)
        val isOff = channel?.importance == NotificationManagerCompat.IMPORTANCE_NONE
        return notifications.areNotificationsEnabled() && !isOff
    }

    private fun showWhole(chat: String, notification: Notification) {
        val shown = if (hidesTexts()) withoutText(notification) else notification
        notifications.notify(chat, OF_A_CHAT, shown)
    }

    private fun notification(
        chat: String,
        title: String,
        text: String,
        needsPerson: Boolean,
        isSilent: Boolean,
    ): NotificationCompat.Builder {
        val open = PhoneActivity.intent(context)
            .setData(uri(chat))
            .putExtra(PhoneActivity.CHAT, chat)
        val onLockedScreen = if (needsPerson) "A chat needs you" else "A chat has finished"

        return NotificationCompat.Builder(context, CHATS)
            .setSmallIcon(context.icon)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(NotificationCompat.BigTextStyle().bigText(text))
            .setCategory(NotificationCompat.CATEGORY_MESSAGE)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .addExtras(Bundle().apply { putBoolean(NEEDS_PERSON, needsPerson) })
            .setSilent(isSilent)
            .setAutoCancel(true)
            .setContentIntent(PendingIntent.getActivity(context, 0, open, FLAGS))
            .setVisibility(NotificationCompat.VISIBILITY_PRIVATE)
            .setPublicVersion(
                NotificationCompat.Builder(context, CHATS)
                    .setSmallIcon(context.icon)
                    .setContentTitle(onLockedScreen)
                    .build()
            )
    }

    private fun withoutText(whole: Notification): Notification =
        NotificationCompat.Builder(context, whole.publicVersion)
            .setCategory(whole.category)
            .setPriority(NotificationCompat.PRIORITY_HIGH)
            .setSilent(NotificationCompat.getGroup(whole) == NotificationCompat.GROUP_KEY_SILENT)
            .setAutoCancel(true)
            .setWhen(whole.`when`)
            .setContentIntent(whole.contentIntent)
            .setVisibility(NotificationCompat.VISIBILITY_PUBLIC)
            .addExtras(Bundle().apply {
                putBoolean(NEEDS_PERSON, whole.extras.getBoolean(NEEDS_PERSON))
                putParcelable(WHOLE, whole)
            })
            .build()

    private fun whole(withoutText: Notification): Notification? =
        BundleCompat.getParcelable(withoutText.extras, WHOLE, Notification::class.java)

    private fun answer(
        chat: String,
        title: String,
        question: String,
        label: String,
        action: String,
    ): NotificationCompat.Action {
        val answer = Intent(context, AnswerReceiver::class.java)
            .setAction(action)
            .setData(uri(chat))
            .putExtra(AnswerReceiver.CHAT, chat)
            .putExtra(AnswerReceiver.TITLE, title)
            .putExtra(AnswerReceiver.QUESTION, question)
        val pending = PendingIntent.getBroadcast(context, 0, answer, FLAGS)

        return NotificationCompat.Action.Builder(0, label, pending)
            .setAuthenticationRequired(true)
            .build()
    }

    /** Keeps the intents of two chats apart. */
    private fun uri(chat: String) = Uri.fromParts("chat", chat, null)

    private companion object {
        const val FLAGS = PendingIntent.FLAG_IMMUTABLE or PendingIntent.FLAG_UPDATE_CURRENT
    }
}
