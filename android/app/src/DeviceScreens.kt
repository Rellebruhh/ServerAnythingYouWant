package io.github.rellebruhh.sayw

import android.app.AlertDialog
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.PersistableBundle
import android.view.WindowManager
import android.view.inputmethod.InputMethodManager
import android.widget.Button
import android.widget.EditText
import android.widget.RadioGroup
import android.widget.Switch
import org.json.JSONObject

/** Copies a text. Android doesn't show what it was if it `isPrivate`. */
fun Context.copy(text: String, isPrivate: Boolean) {
    val clip = ClipData.newPlainText("sayw", text)
    clip.description.extras = PersistableBundle().apply {
        putBoolean("android.content.extra.IS_SENSITIVE", isPrivate)
    }
    getSystemService(ClipboardManager::class.java).setPrimaryClip(clip)
}

/** Pairs this phone with another device, step by step. The program knows how far it is. */
class PairScreen : Screen(R.layout.pair) {
    private val main = Handler(Looper.getMainLooper())
    private val look = Runnable { look() }

    /** The step that is visible now. */
    private var step: String? = null
    private var isVisible = false

    /** Whether this phone shows the code, and the other device uses it. */
    private var isShowing = false

    /** Whether a code was asked for, so that it doesn't happen twice. */
    private var hasBegun = false

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        head(getString(R.string.pair_device))
        window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        isShowing = saved?.getBoolean(IS_SHOWING) ?: false
        val mode = findViewById<RadioGroup>(R.id.mode)
        mode.check(if (isShowing) R.id.show_code else R.id.enter_code)
        mode.setOnCheckedChangeListener { _, id ->
            isShowing = id == R.id.show_code
            startOver()
        }
        on(R.id.scan) { startActivityForResult(Intent(this, ScanScreen::class.java), 0) }
        on(R.id.paste, ::paste)
        findViewById<EditText>(R.id.code).onChange {
            writeOrHide(R.id.problem, null)
            showPairButton()
        }
        findViewById<EditText>(R.id.typed_number).onChange { writeOrHide(R.id.problem, null) }
    }

    override fun onActivityResult(request: Int, result: Int, data: Intent?) {
        super.onActivityResult(request, result, data)
        val code = data?.getStringExtra(ScanScreen.CODE) ?: return
        findViewById<EditText>(R.id.code).setText(code)
        useCode()
    }

    override fun onSaveInstanceState(saved: Bundle) {
        super.onSaveInstanceState(saved)
        saved.putBoolean(IS_SHOWING, isShowing)
    }

    override fun onStart() {
        super.onStart()
        isVisible = true
        main.post(look)
    }

    override fun onStop() {
        isVisible = false
        main.removeCallbacks(look)
        super.onStop()
    }

    override fun onDestroy() {
        // The user has seen how it ended, or doesn't want it any more.
        val app = applicationContext
        if (isFinishing) slowly({ app.ask("EndPairing") }) {}
        super.onDestroy()
    }

    override fun show(state: State?) = Unit

    private fun look() {
        slowlyHere({ ask("Pairing").first().details }) { result ->
            result.onSuccess(::follow)
            main.removeCallbacks(look)
            if (isVisible) main.postDelayed(look, 400)
        }
    }

    private fun follow(now: JSONObject) {
        val next = now.getString("step")
        if (next == "none" && isShowing && !hasBegun) {
            hasBegun = true
            tell(json("Pair" to json("code" to null)))
        }
        if (next == step) return
        step = next
        arrange(next, now, now.optString("name"))
    }

    /** Shows only what belongs to this step. */
    private fun arrange(step: String, now: JSONObject, name: String) {
        val isStart = step == "none" && !isShowing
        show(R.id.mode, step in setOf("none", "connecting", "offering", "failed"))
        write(
            R.id.text,
            when (step) {
                "none" -> getString(if (isStart) R.string.enter_code_hint else R.string.connecting)
                "connecting" -> getString(R.string.connecting)
                "offering" -> getString(R.string.show_code_hint)
                "asking" -> getString(R.string.asking, name)
                "matched" -> getString(R.string.matched, name)
                "showing" -> getString(R.string.showing, name)
                "confirming" -> getString(R.string.confirming, name)
                "paired" -> listOf(
                    getString(R.string.paired, name), getString(R.string.may_manage, name),
                    getString(R.string.may_manage_hint),
                ).joinToString("\n\n")
                else -> getString(R.string.pairing_failed)
            },
        )
        show(R.id.waiting, step in setOf("connecting", "matched", "showing") || step == "none" && isShowing)
        show(R.id.code, isStart)
        val hasCamera = packageManager.hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
        show(R.id.scan, isStart && hasCamera)
        writeOrHide(R.id.own_code, now.optString("code").ifEmpty { null })
        show(R.id.own_code_hint, step == "offering")
        show(R.id.typed_number, step == "asking")
        writeOrHide(R.id.number, now.optString("number").ifEmpty { null })
        writeOrHide(R.id.problem, now.optString("problem").ifEmpty { null })
        when (step) {
            "none", "connecting" -> {
                button(R.id.main, 0, ::useCode)
                button(R.id.other, if (isStart) 0 else R.string.cancel, ::finish)
            }
            "offering" -> {
                val code = now.getString("code")
                button(R.id.main, R.string.copy_code) {
                    copy(code, isPrivate = true)
                    findViewById<Button>(R.id.main).write(getString(R.string.copied))
                }
                button(R.id.other, R.string.share) { share(code) }
            }
            "asking" -> {
                button(R.id.main, R.string.pair, ::useNumber)
                button(R.id.other, R.string.refuse, ::finish)
            }
            "confirming" -> {
                button(R.id.main, R.string.pair) { tell("Agree") }
                button(R.id.other, R.string.refuse, ::finish)
            }
            "paired" -> {
                button(R.id.main, R.string.allow) {
                    tell(json("LetManage" to json("device" to name, "may" to true)), ::finish)
                }
                button(R.id.other, R.string.dont_allow, ::finish)
            }
            "failed" -> {
                button(R.id.main, R.string.try_again, ::startOver)
                button(R.id.other, 0) {}
            }
            else -> {
                button(R.id.main, 0) {}
                button(R.id.other, R.string.cancel, ::finish)
            }
        }
        showPairButton()
        // The keyboard would cover what comes next.
        if (step == "asking") findViewById<EditText>(R.id.typed_number).requestFocus() else {
            getSystemService(InputMethodManager::class.java)
                .hideSoftInputFromWindow(window.decorView.windowToken, 0)
        }
    }

    /** The user either pastes a code, or uses the one that is there. */
    private fun showPairButton() {
        val isStart = step == "none" && !isShowing
        val hasCode = findViewById<EditText>(R.id.code).text.isNotBlank()
        show(R.id.paste, isStart && !hasCode)
        if (isStart) button(R.id.main, if (hasCode) R.string.pair else 0, ::useCode)
    }

    private fun button(id: Int, text: Int, click: () -> Unit) {
        val button = findViewById<Button>(id)
        show(id, text != 0)
        if (text != 0) button.write(getString(text))
        button.setOnClickListener { click() }
    }

    /** Tells the program something, and shows a problem if there is one. */
    private fun tell(request: Any, then: () -> Unit = {}) {
        writeOrHide(R.id.problem, null)
        enable(R.id.main, false)
        slowlyHere({ ask(request) }) { result ->
            enable(R.id.main, true)
            writeOrHide(R.id.problem, result.exceptionOrNull()?.let(::reason))
            HostService.look()
            if (result.isSuccess) then()
        }
    }

    private fun startOver() = tell("EndPairing") {
        step = null
        hasBegun = false
    }

    private fun useCode() {
        val code = findViewById<EditText>(R.id.code).text.toString()
        // All of `sayw pair CODE` may have been copied.
        tell(json("Pair" to json("code" to code.trim().removePrefix("sayw pair").trim())))
    }

    private fun useNumber() =
        tell(json("TypeNumber" to findViewById<EditText>(R.id.typed_number).text.toString()))

    private fun paste() {
        val clip = getSystemService(ClipboardManager::class.java).primaryClip
        val text = clip?.takeIf { it.itemCount > 0 }?.getItemAt(0)?.coerceToText(this)
        findViewById<EditText>(R.id.code).setText(text ?: "")
    }

    private fun share(code: String) {
        val send = Intent(Intent.ACTION_SEND).setType("text/plain").putExtra(Intent.EXTRA_TEXT, code)
        startActivity(Intent.createChooser(send, null))
    }

    private companion object {
        const val IS_SHOWING = "is_showing"
    }
}

/** One paired device, and what it may do here. */
class DeviceScreen : Screen(R.layout.device) {
    private var isBusy = false

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        val name = subject.orEmpty()
        head(name)
        val manages = findViewById<Switch>(R.id.manages)
        // Only for a click of the user, not when the screen changes it.
        manages.setOnClickListener {
            act(json("LetManage" to json("device" to name, "may" to manages.isChecked)))
        }
        on(R.id.remove) {
            AlertDialog.Builder(this)
                .setTitle(getString(R.string.remove_device_question, name))
                .setMessage(R.string.remove_device_hint)
                .setPositiveButton(R.string.remove) { _, _ ->
                    act(json("Unpair" to json("device" to name)), ::finish)
                }
                .setNegativeButton(R.string.cancel, null)
                .show()
        }
    }

    override fun show(state: State?) {
        val device = state?.devices?.find { it.name == subject }
        val delay = device?.delayMs?.let { "%.1f".format(it) }
        val status = when {
            state == null -> getString(R.string.starting)
            device == null -> getString(R.string.unknown_device)
            device.link == Link.Forgotten -> getString(R.string.forgotten)
            device.link == Link.NotConnected -> getString(R.string.offline)
            delay == null -> getString(R.string.connected)
            else -> getString(R.string.connected_with_delay, delay)
        }
        write(R.id.status, status)
        val servers = device?.servers.orEmpty().map { (name, isRunning) ->
            getString(if (isRunning) R.string.its_running else R.string.its_stopped, name)
        }
        write(R.id.its_servers, servers.ifEmpty { listOf(getString(R.string.its_no_servers)) }.joinToString("\n"))
        enable(R.id.manages, device != null && !isBusy)
        if (device != null && !isBusy) findViewById<Switch>(R.id.manages).isChecked = device.manages
        enable(R.id.remove, device != null && !isBusy)
    }

    private fun act(request: Any, then: () -> Unit = {}) {
        isBusy = true
        writeOrHide(R.id.problem, null)
        show(Board.state)
        slowlyHere({ ask(request) }) { result ->
            writeOrHide(R.id.problem, result.exceptionOrNull()?.let(::reason))
            HostService.look()
            if (result.isSuccess) then()
            // The state that is known now is still the one before.
            Handler(Looper.getMainLooper()).postDelayed({ isBusy = false }, 500)
        }
    }
}
