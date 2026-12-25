package io.github.rellebruhh.sayw

import android.app.AlertDialog
import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.provider.DocumentsContract
import android.text.Editable
import android.text.TextWatcher
import android.view.View
import android.view.WindowManager
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.ProgressBar
import java.text.Normalizer

/** Deploys a static site from a directory, or replaces the files of one. */
class SiteScreen : Screen(R.layout.site) {
    /** What stays when the phone is turned. */
    private class Kept(val site: Site?, val deployment: Deployment?)

    private var site: Site? = null
    private var deployment: Deployment? = null
    private var isReading = false
    private lateinit var ram: RamChoice

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        head(subject?.let { getString(R.string.replace_files_of, it) } ?: getString(R.string.new_site))
        ram = RamChoice(findViewById(R.id.ram))
        show(R.id.settings, subject == null)
        on(R.id.select, ::select)
        on(R.id.deploy, ::deploy)
        findViewById<EditText>(R.id.name).onChange { writeOrHide(R.id.name_problem, null) }
        val kept = lastNonConfigurationInstance as? Kept
        site = kept?.site
        deployment = kept?.deployment
        deployment?.onChange = ::showDeployment
        showSite()
        showDeployment()
    }

    @Deprecated("The replacement is in a library that this app doesn't use")
    override fun onRetainNonConfigurationInstance(): Any = Kept(site, deployment)

    override fun onDestroy() {
        deployment?.onChange = null
        super.onDestroy()
    }

    override fun show(state: State?) {
        // Websites hardly need any.
        if (state != null) ram.show(state, state.ram.least)
        enableDeploy()
    }

    private fun select() {
        val documents = DocumentsContract.buildDocumentUri(STORAGE, "primary:Documents")
        val ask = Intent(Intent.ACTION_OPEN_DOCUMENT_TREE)
            .putExtra(DocumentsContract.EXTRA_INITIAL_URI, documents)
        try {
            startActivityForResult(ask, 0)
        } catch (_: ActivityNotFoundException) {
            writeOrHide(R.id.directory_problem, getString(R.string.cant_read_directory))
        }
    }

    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        super.onActivityResult(request, result, data)
        read(data?.data ?: return)
    }

    private fun read(tree: Uri) {
        site = null
        isReading = true
        showSite()
        slowlyHere({ Site.read(this, tree) }) { result ->
            isReading = false
            site = result.getOrNull()
            showSite()
            result.onFailure { error ->
                val reason = if (error is Refused) error.message else getString(R.string.cant_read_directory)
                writeOrHide(R.id.directory_problem, reason)
            }
            val name = findViewById<EditText>(R.id.name)
            if (name.text.isEmpty()) name.setText(site?.let { nameFrom(it.name) }.orEmpty())
        }
    }

    private fun showSite() {
        val site = site
        val files = site?.files?.size ?: 0
        val holds = site?.let {
            resources.getQuantityString(R.plurals.directory_holds, files, it.name, files, sizeOf(it.bytes))
        }
        val leftOut = site?.leftOut?.takeIf { it > 0 }?.let {
            resources.getQuantityString(R.plurals.left_out, it, it)
        }
        val text = when {
            isReading -> getString(R.string.reading_directory)
            holds == null -> getString(R.string.directory_hint)
            else -> listOfNotNull(holds, leftOut).joinToString("\n")
        }
        write(R.id.directory, text)
        val hasNoIndex = site != null && !site.hasIndex
        val problem = if (hasNoIndex) getString(R.string.no_index) else null
        writeOrHide(R.id.directory_problem, problem)
        enableDeploy()
    }

    private fun enableDeploy() {
        val isBusy = isReading || deployment != null
        val state = Board.state
        val isPossible = state != null && state.pause == null &&
            (subject != null || state.problem == null)
        enable(R.id.deploy, !isBusy && isPossible && site?.hasIndex == true)
        enable(R.id.select, !isBusy)
        enable(R.id.name, !isBusy)
    }

    private fun deploy() {
        val site = site ?: return
        val name = subject ?: findViewById<EditText>(R.id.name).text.toString().trim()
        if (!name.matches(NAME)) {
            writeOrHide(R.id.name_problem, getString(R.string.name_wrong))
            return
        }
        writeOrHide(R.id.problem, null)
        val bytes = if (subject == null) ram.bytes else null
        val deployment = Deployment(applicationContext, site, name, bytes)
        deployment.onChange = ::showDeployment
        this.deployment = deployment
        deployment.begin()
        showDeployment()
    }

    private fun showDeployment() {
        val deployment = deployment
        val result = deployment?.result
        if (result != null) {
            this.deployment = null
            if (result.isSuccess) finish()
            writeOrHide(R.id.problem, result.exceptionOrNull()?.let(::reason))
        }
        val isBusy = this.deployment != null
        show(R.id.progress, isBusy)
        val percent = deployment?.percent ?: 0
        findViewById<ProgressBar>(R.id.progress).run {
            isIndeterminate = percent == 100
            progress = percent
        }
        val step = getString(R.string.copying, percent)
        writeOrHide(R.id.progress_text, if (isBusy) step else null)
        // The upload would stop if Android put the app to sleep.
        val stayOn = WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON
        if (isBusy) window.addFlags(stayOn) else window.clearFlags(stayOn)
        enableDeploy()
    }

    private companion object {
        const val STORAGE = "com.android.externalstorage.documents"
        val NAME = Regex("(?=.{1,32}$)[a-z0-9]+(-[a-z0-9]+)*")

        /** The closest name that is possible, such as `my-site` for `My Site`. */
        fun nameFrom(directory: String): String {
            val plain = Normalizer.normalize(directory, Normalizer.Form.NFKD)
                .replace(Regex("\\p{M}+"), "").lowercase()
            return plain.split(Regex("[^a-z0-9]+")).filter { it.isNotEmpty() }
                .joinToString("-").take(32).trimEnd('-')
        }

        fun sizeOf(bytes: Long) = if (bytes < MB) "${(bytes + 1023) / 1024} KB" else atMost(bytes)
    }
}

/** One server: what it is doing, and what can be done with it. */
class ServerScreen : Screen(R.layout.server) {
    private lateinit var ram: RamChoice
    private var isBusy = false

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        val name = subject.orEmpty()
        head(name)
        ram = RamChoice(findViewById(R.id.ram))
        on(R.id.start) {
            act { order("Start", "name" to name, "ram_bytes" to ram.bytes.takeIf { it > 0 }) }
        }
        on(R.id.stop) { act { order("Stop", "name" to name) } }
        on(R.id.replace) { open(SiteScreen::class.java, name) }
        on(R.id.remove) { askToRemove(name) }
    }

    override fun show(state: State?) {
        val server = state?.servers?.find { it.name == subject }
        val isOn = server != null && server.condition != Condition.Stopped
        val isRunning = server?.condition == Condition.Running
        val status = when {
            state == null -> getString(R.string.starting)
            server == null -> getString(R.string.removed)
            else -> describe(server).first
        }
        write(R.id.status, status)
        // Otherwise nobody would know why it can't be started.
        val obstacle = if (server == null || isRunning) null else state.pause ?: state.problem
        writeOrHide(R.id.reason, server?.reason ?: obstacle)
        val access = if (state?.devices.isNullOrEmpty()) R.string.access_nobody else R.string.access_paired
        write(R.id.access, getString(access))
        val canStart = server != null && !isRunning && state.problem == null && state.pause == null
        show(R.id.ram_card, canStart)
        if (canStart) ram.show(state, server.limitBytes)
        show(R.id.start, server != null && !isRunning)
        show(R.id.stop, isOn)
        enable(R.id.start, canStart && !isBusy)
        enable(R.id.stop, isOn && !isBusy)
        enable(R.id.replace, server != null && !isBusy)
        enable(R.id.remove, server != null && !isBusy)
    }

    /** Gives an order, and shows a problem if there is one. */
    private fun act(then: () -> Unit = {}, order: () -> Part) {
        isBusy = true
        writeOrHide(R.id.problem, null)
        show(Board.state)
        slowlyHere(order) { result ->
            isBusy = false
            writeOrHide(R.id.problem, result.exceptionOrNull()?.let(::reason))
            HostService.look()
            if (result.isSuccess) then()
        }
    }

    private fun askToRemove(name: String) {
        val typed = EditText(this).apply {
            id = R.id.name
            hint = name
            isSingleLine = true
            inputType = android.text.InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS or
                android.text.InputType.TYPE_TEXT_VARIATION_VISIBLE_PASSWORD or
                android.text.InputType.TYPE_CLASS_TEXT
        }
        val room = FrameLayout(this)
        val side = (20 * resources.displayMetrics.density).toInt()
        room.setPadding(side, 0, side, 0)
        room.addView(typed)
        val dialog = AlertDialog.Builder(this)
            .setTitle(getString(R.string.remove_server, name))
            .setMessage(R.string.remove_server_hint)
            .setView(room)
            .setPositiveButton(R.string.remove) { _, _ ->
                act({ finish() }) { order("Remove", "name" to name, "may_delete" to true) }
            }
            .setNegativeButton(R.string.cancel, null)
            .show()
        val remove = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
        remove.isEnabled = false
        typed.onChange { remove.isEnabled = typed.text.toString().trim() == name }
    }
}

/** Does this whenever the user changes the text. */
fun EditText.onChange(what: () -> Unit) = addTextChangedListener(object : TextWatcher {
    override fun afterTextChanged(text: Editable) = what()
    override fun beforeTextChanged(text: CharSequence, start: Int, count: Int, after: Int) = Unit
    override fun onTextChanged(text: CharSequence, start: Int, before: Int, count: Int) = Unit
})
