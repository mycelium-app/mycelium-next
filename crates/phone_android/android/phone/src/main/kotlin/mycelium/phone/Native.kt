package mycelium.phone

import java.nio.ByteBuffer

/** The Rust half of an app, `src/native.rs`. */
object Native {
    init {
        java.lang.System.loadLibrary("phone")
    }

    @JvmStatic external fun start(
        application: PhoneApplication,
        system: System,
        tag: String,
        folder: String,
    )

    @JvmStatic external fun leaveContextToWindow()

    /** Whether this app is the one of the two that connects. */
    @JvmStatic external fun holdsLogin(): Boolean

    /** `stream` is a descriptor, or -1. */
    @JvmStatic external fun askedByOther(question: ByteArray, stream: Int): ByteArray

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
