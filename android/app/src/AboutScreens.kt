package io.github.rellebruhh.sayw

import android.content.ActivityNotFoundException
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.system.Os
import android.system.OsConstants
import android.widget.ArrayAdapter
import android.widget.Button
import android.widget.ListView

/** The settings that matter for a server, and what helps to find a mistake. */
class AboutScreen : Screen(R.layout.about) {
    private var diagnostics = ""

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        head(getString(R.string.app_name))
        on(R.id.allow_background, ::allowBackground)
        on(R.id.copy) {
            copy(diagnostics, isPrivate = false)
            findViewById<Button>(R.id.copy).write(getString(R.string.copied))
        }
        on(R.id.licences) { open(LicencesScreen::class.java) }
        on(R.id.source) {
            try {
                startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(SOURCE)))
            } catch (_: ActivityNotFoundException) {
                // There is no browser.
            }
        }
        val (name, number) = version()
        write(R.id.version, getString(R.string.version, name, number))
    }

    override fun show(state: State?) {
        val isAllowed = mayStayInBackground()
        val background = if (isAllowed) R.string.background_allowed else R.string.background_restricted_hint
        write(R.id.background, getString(background))
        show(R.id.allow_background, !isAllowed)
        diagnostics = describe(state, isAllowed)
        write(R.id.diagnostics, diagnostics)
    }

    private fun version(): Pair<String, Long> {
        val info = packageManager.getPackageInfo(packageName, 0)
        @Suppress("DEPRECATION")
        val number = if (Build.VERSION.SDK_INT >= 28) info.longVersionCode else info.versionCode.toLong()
        return info.versionName.orEmpty() to number
    }

    /** Nothing in here identifies the user, unless the name of a server or a device does. */
    private fun describe(state: State?, isAllowed: Boolean): String {
        val (name, number) = version()
        val ram = state?.ram?.let { "${atMost(it.total)}, up to ${atMost(it.most)} for servers" }
        val servers = state?.servers.orEmpty().map { it.condition }
        val devices = state?.devices.orEmpty().map { it.link }
        val crash = App.lastCrash(this)
        return listOfNotNull(
            "sayw $name ($number), ${Build.SUPPORTED_ABIS.firstOrNull()}",
            "Android ${Build.VERSION.RELEASE} (API ${Build.VERSION.SDK_INT}), " +
                "${Build.MANUFACTURER} ${Build.MODEL}",
            "Linux ${Os.uname().release}, pages of ${Os.sysconf(OsConstants._SC_PAGESIZE) / 1024} KB",
            "RAM: ${ram ?: "unknown"}",
            "Servers: $servers, devices: $devices",
            "Paused: ${state?.pause ?: "no"}",
            "Problem: ${state?.problem ?: Board.problem ?: "none"}",
            "Background use: ${if (isAllowed) "allowed" else "restricted"}",
            crash?.let { "Last crash of the app:\n$it" },
            "Log:",
            Program(this).log().trim().lines().takeLast(LINES).joinToString("\n"),
        ).joinToString("\n")
    }

    private companion object {
        const val SOURCE = "https://github.com/Rellebruhh/ServerAnythingYouWant"
        const val LINES = 30
    }
}

/** Who made the parts of this app, and under which licences. */
class LicencesScreen : Screen(R.layout.licences) {
    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        head(getString(R.string.licences))
        val lines = assets.open("licences.txt").bufferedReader().use { it.readLines() }
        findViewById<ListView>(R.id.lines).adapter = ArrayAdapter(this, R.layout.licence_line, lines)
    }

    override fun show(state: State?) = Unit
}
