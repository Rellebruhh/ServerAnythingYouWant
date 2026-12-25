package io.github.rellebruhh.sayw

import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.DocumentsContract
import android.provider.DocumentsContract.Document
import java.io.EOFException
import java.io.FileNotFoundException
import java.io.IOException
import java.io.InputStream
import java.io.OutputStream
import org.json.JSONArray
import org.json.JSONObject

/** A file of a website that isn't in this app yet. */
class SiteFile(val path: String, val uri: Uri, val bytes: Long)

/** The files in a directory that the user has selected, which is the `tree`. */
class Site(val tree: Uri, val name: String, val files: List<SiteFile>, val leftOut: Int) {
    val bytes = files.sumOf { it.bytes }
    val hasIndex = files.any { it.path == "index.html" }

    companion object {
        /** More than this, and it isn't a website. The program knows the exact limit. */
        private const val MOST_FILES = 60_000

        /** Lists the directory. The program says what may be published, so that `.env`, `.git`
         *  and keys stay out. */
        fun read(context: Context, tree: Uri): Site {
            val root = DocumentsContract.getTreeDocumentId(tree)
            val files = ArrayList<SiteFile>()
            var leftOut = 0
            val folders = ArrayDeque(listOf(root to ""))
            while (folders.isNotEmpty() && files.size < MOST_FILES) {
                val (folder, path) = folders.removeFirst()
                val entries = entries(context, tree, folder, path)
                val isPublishable = publishable(context, entries.map { it.file.path })
                for ((entry, fits) in entries.zip(isPublishable)) {
                    when {
                        !fits -> leftOut++
                        entry.isFolder -> folders.add(entry.id to "${entry.file.path}/")
                        else -> files.add(entry.file)
                    }
                }
            }
            return Site(tree, name(context, tree, root), files, leftOut)
        }

        private class Entry(val id: String, val isFolder: Boolean, val file: SiteFile)

        private fun entries(context: Context, tree: Uri, folder: String, path: String): List<Entry> {
            val children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, folder)
            val columns = arrayOf(
                Document.COLUMN_DOCUMENT_ID, Document.COLUMN_DISPLAY_NAME,
                Document.COLUMN_MIME_TYPE, Document.COLUMN_SIZE,
            )
            val found = context.contentResolver.query(children, columns, null, null, null)
            return found?.use { row ->
                val entries = ArrayList<Entry>()
                while (row.moveToNext()) {
                    val id = row.getString(0)
                    val uri = DocumentsContract.buildDocumentUriUsingTree(tree, id)
                    val isFolder = row.getString(2) == Document.MIME_TYPE_DIR
                    val bytes = when {
                        isFolder -> 0
                        row.isNull(3) -> count(context, uri)
                        else -> row.getLong(3)
                    }
                    val file = SiteFile(path + row.getString(1), uri, bytes)
                    entries.add(Entry(id, isFolder, file))
                }
                entries
            } ?: throw IOException()
        }

        /** Not every app that offers files knows how large they are. */
        private fun count(context: Context, file: Uri): Long {
            val content = context.contentResolver.openInputStream(file)
            return content?.use { it.copyTo(NowhereStream()) } ?: throw IOException()
        }

        private class NowhereStream : OutputStream() {
            override fun write(byte: Int) = Unit
            override fun write(bytes: ByteArray, from: Int, count: Int) = Unit
        }

        private fun name(context: Context, tree: Uri, root: String): String {
            val folder = DocumentsContract.buildDocumentUriUsingTree(tree, root)
            val columns = arrayOf(Document.COLUMN_DISPLAY_NAME)
            val found = context.contentResolver.query(folder, columns, null, null, null)
            return found?.use { row -> if (row.moveToFirst()) row.getString(0) else null }.orEmpty()
        }

        /** Asks about a few at a time, because messages can't be long. */
        private fun publishable(context: Context, paths: List<String>): List<Boolean> {
            val answers = ArrayList<Boolean>()
            var some = JSONArray()
            var bytes = 0
            fun askNow() {
                if (some.length() == 0) return
                val answer = context.ask(json("Publishable" to some)).single().list
                if (answer.size != some.length()) throw EOFException()
                answers.addAll(answer.map { it == true })
                some = JSONArray()
                bytes = 0
            }
            for (path in paths) {
                val more = JSONObject.quote(path).toByteArray().size + 1
                if (bytes + more > 24 * 1024) askNow()
                some.put(path)
                bytes += more
            }
            askNow()
            return answers
        }
    }
}

/** A website on its way into the app. It goes on if its screen is turned or closed. */
class Deployment(
    private val context: Context,
    private val site: Site,
    private val name: String,
    /** How much RAM a new server may use, or `null` to replace the files of one. */
    private val ramBytes: Long?,
) {
    // Only the main thread uses these.
    var percent = 0
        private set
    var result: Result<Unit>? = null
        private set

    /** The screen that shows it. */
    var onChange: (() -> Unit)? = null

    fun begin() = slowly({ keepAccess { send() } }) { result ->
        this.result = result
        HostService.look()
        onChange?.invoke()
    }

    /** The right to read the directory would otherwise end when its screen is closed. */
    private fun keepAccess(during: () -> Unit) {
        val files = context.contentResolver
        val read = Intent.FLAG_GRANT_READ_URI_PERMISSION
        val isKept = runCatching { files.takePersistableUriPermission(site.tree, read) }.isSuccess
        try {
            during()
        } finally {
            if (isKept) files.releasePersistableUriPermission(site.tree, read)
        }
    }

    private fun send() {
        val size = json("files" to site.files.size, "bytes" to site.bytes)
        val order = if (ramBytes == null) {
            json("Update" to json("name" to name, "size" to size))
        } else {
            json("RunSite" to json("name" to name, "ram_bytes" to ramBytes, "size" to size))
        }
        Talk(context).use { talk ->
            talk.say(json("Order" to order))
            val first = talk.outcome()
            if (first.kind != "SendFiles") throw IOException()
            try {
                sendFiles(talk)
            } catch (error: IOException) {
                // The program may have said what is wrong, and then hung up.
                if (error !is Refused) runCatching { talk.outcome() }.onFailure { answer ->
                    if (answer is Refused) throw answer
                }
                throw error
            }
            talk.outcome()
        }
    }

    /** Opens a file that may be gone by now. */
    private fun open(file: SiteFile): InputStream? = try {
        context.contentResolver.openInputStream(file.uri)
    } catch (_: FileNotFoundException) {
        null
    } catch (_: SecurityException) {
        null
    }

    private fun sendFiles(talk: Talk) {
        var sent = 0L
        var shown = 0
        for (file in site.files) {
            talk.say(json("path" to file.path, "bytes" to file.bytes))
            val isWhole = open(file)?.use { content ->
                talk.send(content, file.bytes) { bytes ->
                    sent += bytes
                    val now = (sent * 100 / site.bytes.coerceAtLeast(1)).toInt()
                    if (now != shown) {
                        shown = now
                        onMain {
                            percent = now
                            onChange?.invoke()
                        }
                    }
                }
            }
            if (isWhole != true) {
                throw Refused(context.getString(R.string.file_changed, file.path))
            }
        }
    }
}
