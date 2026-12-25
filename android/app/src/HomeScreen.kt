package io.github.rellebruhh.sayw

import android.Manifest
import android.annotation.SuppressLint
import android.app.Activity
import android.content.ActivityNotFoundException
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.os.PowerManager
import android.provider.Settings
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.TextView

/** The phone, its servers and the paired devices. */
class HomeScreen : Screen(R.layout.home) {
    private class Notice(
        val title: Int, val detail: String, val action: Int = 0, val click: () -> Unit = {},
    )

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        head(getString(R.string.app_name))
        on(R.id.about) { open(AboutScreen::class.java) }
        on(R.id.new_server) { open(SiteScreen::class.java) }
        on(R.id.pair_device) { open(PairScreen::class.java) }
    }

    override fun show(state: State?) {
        enable(R.id.new_server, state != null && state.problem == null && state.pause == null)
        enable(R.id.pair_device, state != null)
        if (state == null) {
            val problem = Board.problem
            write(R.id.subtitle, getString(if (problem == null) R.string.starting else R.string.not_running))
            showNotices(listOfNotNull(problem?.let { Notice(R.string.not_running, it) }))
            return
        }
        head(state.name)
        val connected = state.connected
        write(
            R.id.subtitle,
            if (connected == 0) getString(R.string.ready)
            else resources.getQuantityString(R.plurals.ready_with, connected, connected),
        )
        showNotices(notices(state))
        showMemory(state)
        findViewById<ViewGroup>(R.id.servers).fill(state.servers, R.layout.row) { row, server ->
            val (detail, colour) = describe(server)
            row.showRow(server.name, detail, colour) { open(ServerScreen::class.java, server.name) }
        }
        show(R.id.no_servers, state.servers.isEmpty())
        findViewById<ViewGroup>(R.id.devices).fill(state.devices, R.layout.row) { row, device ->
            val (link, colour) = when (device.link) {
                Link.Connected -> R.string.connected to R.color.fine
                Link.NotConnected -> R.string.offline_short to R.color.border
                Link.Forgotten -> R.string.forgotten_short to R.color.danger
            }
            val words = getString(link)
            val detail = if (device.manages) getString(R.string.manages, words) else words
            row.showRow(device.name, detail, colour) { open(DeviceScreen::class.java, device.name) }
        }
        show(R.id.no_devices, state.devices.isEmpty())
    }

    /** What is in the way, the most important first. */
    private fun notices(state: State): List<Notice> = listOfNotNull(
        state.pause?.let { Notice(R.string.paused, it) },
        state.problem?.let { Notice(R.string.cant_host, it) },
        when {
            !state.isNeeded -> null
            !mayStayInBackground() -> Notice(
                R.string.background_restricted, getString(R.string.background_restricted_hint),
                R.string.allow_background, ::allowBackground,
            )
            !mayNotify() -> Notice(
                R.string.notifications_off, getString(R.string.notifications_off_hint),
                R.string.allow_notifications, ::allowNotifications,
            )
            else -> null
        },
    )

    private fun showNotices(notices: List<Notice>) =
        findViewById<ViewGroup>(R.id.notices).fill(notices, R.layout.notice) { view, notice ->
            view.findViewById<TextView>(R.id.name).write(getString(notice.title))
            view.findViewById<TextView>(R.id.detail).write(notice.detail)
            val button = view.findViewById<Button>(R.id.action)
            button.visibility = if (notice.action == 0) View.GONE else View.VISIBLE
            if (notice.action != 0) button.write(getString(notice.action))
            button.setOnClickListener { notice.click() }
        }

    private fun showMemory(state: State) {
        show(R.id.memory, true)
        findViewById<Rail>(R.id.rail).show(state.ram, state.servers)
        val running = state.servers.filter { it.condition == Condition.Running }
        val used = state.ram.total - state.ram.available - running.sumOf { it.usedBytes }
        val legend = listOf(
            R.color.ram_in_use to getString(R.string.in_use, atMost(used.coerceAtLeast(0))),
            R.color.ram_servers to getString(R.string.for_servers, atMost(running.sumOf { it.limitBytes })),
            R.color.ram_available to getString(R.string.available, atMost(state.ram.most)),
            R.color.ram_reserved to getString(R.string.reserved, atMost(state.ram.reserved(running))),
        )
        val text = SpannableStringBuilder()
        for ((colour, words) in legend) {
            if (text.isNotEmpty()) text.append("   ")
            text.append("■", ForegroundColorSpan(getColor(colour)), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
            text.append("\u00A0").append(words.replace(' ', '\u00A0'))
        }
        val view = findViewById<TextView>(R.id.legend)
        if (view.text.toString() != text.toString()) {
            view.text = text
            view.contentDescription = legend.joinToString { it.second }
        }
    }

    private fun mayNotify() = Build.VERSION.SDK_INT < 33 ||
        checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) == PackageManager.PERMISSION_GRANTED

    private fun allowNotifications() {
        if (Build.VERSION.SDK_INT < 33) return
        val permission = Manifest.permission.POST_NOTIFICATIONS
        val saved = getPreferences(MODE_PRIVATE)
        // Android asks only twice. After that, only its settings can change it.
        if (shouldShowRequestPermissionRationale(permission) || !saved.getBoolean(HAS_ASKED, false)) {
            saved.edit().putBoolean(HAS_ASKED, true).apply()
            requestPermissions(arrayOf(permission), 0)
        } else {
            val settings = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS)
            startActivity(settings.putExtra(Settings.EXTRA_APP_PACKAGE, packageName))
        }
    }

    private companion object {
        const val HAS_ASKED = "has_asked_for_notifications"
    }
}

/** What a server is doing, in words, and the colour that goes with it. */
fun Context.describe(server: Server): Pair<String, Int> {
    val limit = atMost(server.limitBytes)
    return when (server.condition) {
        Condition.Running -> {
            val used = if (server.usedBytes < MB) "< 1 MB" else atMost(server.usedBytes)
            getString(R.string.running, used, limit) to R.color.fine
        }
        Condition.Paused -> getString(R.string.paused_server) to R.color.danger
        Condition.NotStarted -> getString(R.string.not_started) to R.color.danger
        Condition.Stopped -> getString(R.string.stopped, limit) to R.color.border
        Condition.RanOutOfRam -> getString(R.string.out_of_memory, limit) to R.color.danger
        Condition.Failed -> getString(R.string.failed) to R.color.danger
    }
}

/** Whether Android lets the app go on while nobody uses the phone. */
fun Context.mayStayInBackground() =
    getSystemService(PowerManager::class.java).isIgnoringBatteryOptimizations(packageName)

/** Asks the user to allow that. Google's shop accepts this only from some apps, but this one
 *  isn't there. */
@SuppressLint("BatteryLife")
fun Activity.allowBackground() {
    val ask = Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS)
    try {
        startActivity(ask.setData(Uri.fromParts("package", packageName, null)))
    } catch (_: ActivityNotFoundException) {
        startActivity(Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS))
    }
}
