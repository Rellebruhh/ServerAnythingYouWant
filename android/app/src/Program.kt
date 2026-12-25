package io.github.rellebruhh.sayw

import android.content.Context
import android.net.LocalSocket
import android.net.LocalSocketAddress
import android.os.Build
import android.provider.Settings
import java.io.BufferedInputStream
import java.io.Closeable
import java.io.DataInputStream
import java.io.EOFException
import java.io.File
import java.io.IOException
import java.io.InputStream
import java.nio.ByteBuffer
import org.json.JSONObject
import org.json.JSONTokener

/** The program does as little as Android lets it, and says why something can't be done. */
class Refused(reason: String) : IOException(reason)

/** One part of an answer: its kind, and what belongs to it. */
class Part(val kind: String, private val content: Any?) {
    /** What belongs to it, if that has names. */
    val details: JSONObject
        get() = content as? JSONObject ?: JSONObject()

    /** What belongs to it, if that is a text. */
    val text: String?
        get() = content as? String

    /** What belongs to it, if that is a list. */
    val list: List<Any>
        get() = (content as? org.json.JSONArray)?.let { all -> List(all.length(), all::get) }.orEmpty()
}

/** The program that does all the work. It ends together with this app, or once its input does. */
class Program(private val context: Context) {
    private val said = File(context.noBackupFilesDir, "program.txt")

    /** Starts it. It waits by itself until an earlier run has ended. */
    fun start(): Process {
        // Android lets apps run programs only from there.
        val file = File(context.applicationInfo.nativeLibraryDir, "libsayw.so")
        val chosen = Settings.Global.getString(context.contentResolver, Settings.Global.DEVICE_NAME)
        val name = chosen?.ifBlank { null } ?: Build.MODEL
        return ProcessBuilder(
            file.path, "internal-phone", "--name=$name", "--", folder(context).path,
        ).apply {
            directory(context.noBackupFilesDir)
            environment()["HOME"] = context.noBackupFilesDir.path
            environment()["TMPDIR"] = context.cacheDir.path
            redirectErrorStream(true)
            redirectOutput(said)
        }.start()
    }

    /** What it has said since it was started last. */
    fun log(): String = runCatching { said.readText() }.getOrDefault("")

    /** Why it has ended, if it has said so. */
    fun lastWords(): String? =
        log().substringAfterLast("sayw: ", "").trim().ifEmpty { null }?.let(::sentence)

    companion object {
        /** Everything that it saves. Android never copies this folder to another place. */
        fun folder(context: Context) = File(context.noBackupFilesDir, "sayw")
    }
}

/**
 * One conversation with the program: messages of a length and JSON, one after another. Never
 * start one on the main thread.
 */
class Talk(context: Context) : Closeable {
    private val socket = LocalSocket()
    private val input: DataInputStream

    init {
        val door = File(Program.folder(context), "run/app").path
        try {
            socket.connect(LocalSocketAddress(door, LocalSocketAddress.Namespace.FILESYSTEM))
            socket.soTimeout = PATIENCE_MS
        } catch (error: IOException) {
            socket.close()
            throw error
        }
        input = DataInputStream(BufferedInputStream(socket.inputStream))
    }

    /** Says something: a JSON object, or a word. */
    fun say(message: Any) {
        val text = if (message is String) JSONObject.quote(message) else message.toString()
        val bytes = text.toByteArray()
        if (bytes.size > MOST_BYTES) throw IOException("this message is too long")
        val whole = ByteBuffer.allocate(bytes.size + 2).putShort(bytes.size.toShort()).put(bytes)
        socket.outputStream.write(whole.array())
    }

    /** Hears the next part of the answer, or `null` after the last one. */
    fun hear(): Part? {
        val length = try {
            input.readUnsignedShort()
        } catch (_: EOFException) {
            return null
        }
        val bytes = ByteArray(length)
        input.readFully(bytes)
        return when (val value = JSONTokener(String(bytes)).nextValue()) {
            is JSONObject -> value.keys().next().let { kind -> Part(kind, value.get(kind)) }
            else -> Part(value.toString(), null)
        }
    }

    /** Sends exactly this many bytes. Returns whether there were as many, and no more. */
    fun send(content: InputStream, bytes: Long, onSent: (Int) -> Unit): Boolean {
        val block = ByteArray(BLOCK_BYTES)
        var left = bytes
        while (left > 0) {
            val read = content.read(block, 0, minOf(left, block.size.toLong()).toInt())
            if (read < 0) return false
            socket.outputStream.write(block, 0, read)
            left -= read
            onSent(read)
        }
        return content.read() < 0
    }

    override fun close() = socket.close()

    private companion object {
        /** Starting a server can take a minute. */
        const val PATIENCE_MS = 120_000
        const val MOST_BYTES = 32 * 1024
        const val BLOCK_BYTES = 128 * 1024
    }
}

/** Asks for something. Returns the parts of the answer, or fails with the reason. */
fun Context.ask(request: Any): List<Part> = Talk(this).use { talk ->
    talk.say(request)
    val parts = ArrayList<Part>()
    while (true) {
        val part = talk.hear() ?: throw EOFException()
        when (part.kind) {
            "Done" -> return parts
            "Problem" -> throw part.refusal()
            else -> parts.add(part)
        }
    }
    @Suppress("UNREACHABLE_CODE")
    parts
}

/** Gives an order. Returns how it went, or fails with the reason. */
fun Context.order(name: String, vararg details: Pair<String, Any?>): Part = Talk(this).use { talk ->
    talk.say(json("Order" to json(name to json(*details))))
    talk.outcome()
}

/** Waits until an order is carried out. */
fun Talk.outcome(): Part {
    while (true) {
        val part = hear() ?: throw EOFException()
        when (part.kind) {
            "Step", "Row" -> continue
            "Problem" -> throw part.refusal()
            else -> return part
        }
    }
}

private fun Part.refusal() = Refused(sentence(details.getString("text")))

/** A JSON object with these names and values. */
fun json(vararg values: Pair<String, Any?>) = JSONObject().apply {
    for ((name, value) in values) put(name, value ?: JSONObject.NULL)
}

/** The text with this name, or `null` if there is none. */
fun JSONObject.textOrNull(name: String): String? = if (isNull(name)) null else getString(name)

/** Starts with a capital letter and ends with a full stop. Numbers stay with their units. */
fun sentence(text: String): String {
    val start = text.trim().replaceFirstChar(Char::uppercaseChar)
        .replace(" °C", "\u00A0°C").replace(" %", "\u00A0%")
    return if (start.isEmpty() || start.last() in ".!?") start else "$start."
}
