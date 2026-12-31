package mycelium.chats

import android.app.Application
import java.nio.ByteBuffer

/** The Rust half of the app, `src/native.rs`. */
object Native {
    init {
        java.lang.System.loadLibrary("chats_android")
    }

    @JvmStatic external fun start(application: Application, system: System, folder: String)

    @JvmStatic external fun leaveContextToWindow()

    @JvmStatic external fun hasJoined(): Boolean

    @JvmStatic external fun setInFront(isInFront: Boolean)

    @JvmStatic external fun networkChanged()

    @JvmStatic external fun open(chat: String)

    @JvmStatic external fun answer(chat: String, title: String, question: String, allows: Boolean)

    @JvmStatic external fun setAllowed(
        isCameraRefused: Boolean,
        notifications: Boolean,
        background: Boolean,
    )

    @JvmStatic external fun look(picture: ByteBuffer, width: Int, height: Int, stride: Int)
}
