package mycelium.phone

import android.app.Service
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.os.Binder
import android.os.IBinder
import android.os.Parcel
import android.os.ParcelFileDescriptor
import android.os.RemoteException
import android.util.Log
import java.util.concurrent.CompletableFuture
import java.util.concurrent.ExecutionException
import java.util.concurrent.TimeUnit
import java.util.concurrent.TimeoutException

private const val CHATS = "mycelium.chats"
private const val WORKSPACES = "mycelium.workspaces"
private const val SERVICE = "mycelium.phone.ShareService"
private const val ASKS = "mycelium.phone.Share"
private const val QUESTION = IBinder.FIRST_CALL_TRANSACTION
private const val ANSWERS_WITHIN_S = 10L

/** The other of the two apps. What they say to each other is in `src/standing.rs`. */
class OtherApp(private val context: Context) {
    private val name = if (context.packageName == CHATS) WORKSPACES else CHATS
    private var bound: Bound? = null

    /** One of the numbers in `src/system.rs`. */
    fun presence(): Int {
        val packages = context.packageManager
        val isThere = try {
            packages.getApplicationInfo(name, 0).enabled
        } catch (_: PackageManager.NameNotFoundException) {
            false
        }
        val service = Intent().setClassName(name, SERVICE)

        return when {
            !isOurs() -> GONE
            isAlive() -> THERE
            !isThere -> GONE
            packages.resolveService(service, 0) == null -> OLD
            else -> THERE
        }
    }

    /** Waits for the answer, so never on the main thread. Null if there is none. */
    fun ask(question: ByteArray, stream: ParcelFileDescriptor?): ByteArray? {
        val other = binder() ?: return null
        val data = Parcel.obtain()
        val reply = Parcel.obtain()
        return try {
            data.writeInterfaceToken(ASKS)
            data.writeByteArray(question)
            data.writeTypedObject(stream, 0)
            if (other.transact(QUESTION, data, reply, 0)) {
                reply.readException()
                reply.createByteArray()
            } else {
                null
            }
        } catch (error: RemoteException) {
            Log.w("gpui", "the other app went away: ${error.javaClass.simpleName}")
            null
        } catch (error: SecurityException) {
            Log.w("gpui", "the other app refuses this one: ${error.javaClass.simpleName}")
            null
        } finally {
            data.recycle()
            reply.recycle()
        }
    }

    /** Another app could carry the name while ours is not installed. */
    private fun isOurs() = context.packageManager.checkSignatures(context.packageName, name) ==
        PackageManager.SIGNATURE_MATCH

    /** One that was disabled may still run, and be connected. */
    @Synchronized
    private fun isAlive() = bound?.binder?.getNow(null)?.isBinderAlive == true

    @Synchronized
    private fun binder(): IBinder? {
        if (!isOurs()) {
            return null
        }

        bound?.let { last ->
            if (last.binder.getNow(null)?.isBinderAlive == true) {
                return last.binder.getNow(null)
            }

            context.unbindService(last)
            bound = null
        }

        val next = Bound()
        val service = Intent().setClassName(name, SERVICE)
        val isBound = try {
            context.bindService(service, next, Context.BIND_AUTO_CREATE)
        } catch (_: SecurityException) {
            false
        }
        bound = next
        if (!isBound) {
            return null
        }

        return try {
            next.binder.get(ANSWERS_WITHIN_S, TimeUnit.SECONDS)
        } catch (_: TimeoutException) {
            null
        } catch (_: ExecutionException) {
            null
        }
    }

    private class Bound : ServiceConnection {
        val binder = CompletableFuture<IBinder?>()

        override fun onServiceConnected(name: ComponentName, service: IBinder) {
            binder.complete(service)
        }

        override fun onNullBinding(name: ComponentName) {
            binder.complete(null)
        }

        override fun onBindingDied(name: ComponentName) {
            binder.complete(null)
        }

        override fun onServiceDisconnected(name: ComponentName) = Unit
    }

    private companion object {
        const val GONE = 0
        const val OLD = 1
        const val THERE = 2
    }
}

/** Answers the other app, and nobody else. */
class ShareService : Service() {
    private val answers = object : Binder() {
        override fun onTransact(code: Int, data: Parcel, reply: Parcel?, flags: Int): Boolean {
            if (code != QUESTION) {
                return super.onTransact(code, data, reply, flags)
            }

            val caller = getCallingUid()
            if (packageManager.checkSignatures(applicationInfo.uid, caller) !=
                PackageManager.SIGNATURE_MATCH
            ) {
                throw SecurityException("only for the other app")
            }

            data.enforceInterface(ASKS)
            val question = data.createByteArray() ?: return false
            val stream = data.readTypedObject(ParcelFileDescriptor.CREATOR)
            val answer = Native.askedByOther(question, stream?.detachFd() ?: -1)
            reply?.writeNoException()
            reply?.writeByteArray(answer)
            return true
        }
    }

    override fun onBind(intent: Intent?): IBinder = answers
}
