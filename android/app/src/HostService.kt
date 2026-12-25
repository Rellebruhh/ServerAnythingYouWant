package io.github.rellebruhh.sayw

import android.annotation.SuppressLint
import android.app.Notification
import android.app.NotificationChannel
import android.app.NotificationManager
import android.app.PendingIntent
import android.app.Service
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.ServiceInfo
import android.net.ConnectivityManager
import android.net.LinkProperties
import android.net.Network
import android.net.wifi.WifiManager
import android.os.BatteryManager
import android.os.Build
import android.os.Handler
import android.os.HandlerThread
import android.os.IBinder
import android.os.Looper
import android.os.PowerManager
import android.os.SystemClock
import java.io.IOException
import kotlin.concurrent.thread
import org.json.JSONObject

/**
 * Keeps the program running while it is needed, also when nobody looks at the app, and tells it
 * what only Android knows: how the battery is, and that the network has changed.
 */
class HostService : Service() {
    private val worker = HandlerThread("host")
    private lateinit var work: Handler
    private val main = Handler(Looper.getMainLooper())
    private val program by lazy { Program(this) }

    // Only the worker uses these.
    private var process: Process? = null
    private var started = 0L
    private var rest = FIRST_REST_MS
    private var battery: JSONObject? = null
    private var hasToldBattery = false
    private var isPluggedIn = false
    private var problem: String? = null
    private var lastWatched = SystemClock.elapsedRealtime()

    /** What the notification says now. */
    @Volatile
    private var shown: Pair<String, String>? = null

    private val awake by lazy {
        getSystemService(PowerManager::class.java)
            .newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "sayw:servers")
            .apply { setReferenceCounted(false) }
    }

    // Newer versions ignore it unless somebody looks at the app.
    @Suppress("DEPRECATION")
    private val wifi by lazy {
        applicationContext.getSystemService(WifiManager::class.java)
            .createWifiLock(WifiManager.WIFI_MODE_FULL_HIGH_PERF, "sayw:servers")
            .apply { setReferenceCounted(false) }
    }

    private val run = Runnable { runProgram() }
    private val look = Runnable { look() }
    private val tellNetwork = Runnable {
        try {
            ask("NetworkChanged")
        } catch (_: IOException) {
            // It isn't running now, and looks for networks when it starts.
        }
    }

    private val power = object : BroadcastReceiver() {
        override fun onReceive(context: Context, intent: Intent) = follow(intent)
    }

    private val network = object : ConnectivityManager.NetworkCallback() {
        override fun onAvailable(network: Network) = changed()
        override fun onLost(network: Network) = changed()
        override fun onLinkPropertiesChanged(network: Network, now: LinkProperties) = changed()

        // Several of these come at once.
        private fun changed() {
            work.removeCallbacks(tellNetwork)
            work.postDelayed(tellNetwork, 1000)
        }
    }

    override fun onBind(intent: Intent?): IBinder? = null

    override fun onCreate() {
        super.onCreate()
        val channel = NotificationChannel(
            CHANNEL, getString(R.string.channel), NotificationManager.IMPORTANCE_LOW,
        )
        getSystemService(NotificationManager::class.java).createNotificationChannel(channel)
        worker.start()
        work = Handler(worker.looper)
        if (!comeToFront()) return
        current = this
        work.post(run)
        registerReceiver(power, IntentFilter(Intent.ACTION_BATTERY_CHANGED), null, work)
        getSystemService(ConnectivityManager::class.java)
            .registerDefaultNetworkCallback(network, work)
    }

    override fun onStartCommand(intent: Intent?, flags: Int, startId: Int): Int {
        // Each start has to be answered like this.
        if (!comeToFront()) stopSelf()
        return START_STICKY
    }

    override fun onDestroy() {
        if (current === this) {
            current = null
            unregisterReceiver(power)
            getSystemService(ConnectivityManager::class.java).unregisterNetworkCallback(network)
            Board.update(null, null)
        }
        work.removeCallbacksAndMessages(null)
        work.post {
            try {
                // It stops all servers, and then ends.
                process?.outputStream?.close()
            } catch (_: IOException) {
                // It has ended already.
            }
            process = null
            letSleep()
        }
        worker.quitSafely()
        super.onDestroy()
    }

    /** Android only lets a service go on if it shows a notification. Returns whether it may. */
    private fun comeToFront(): Boolean {
        val (title, text) = shown ?: (getString(R.string.starting) to "")
        val notification = notification(title, text)
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                val type = ServiceInfo.FOREGROUND_SERVICE_TYPE_SPECIAL_USE
                startForeground(NOTIFICATION, notification, type)
            } else {
                startForeground(NOTIFICATION, notification)
            }
            return true
        } catch (_: IllegalStateException) {
            // Android has ended the app, and doesn't let it come back by itself. The user can.
            val over = getString(R.string.stopped_by_android)
            val hint = getString(R.string.stopped_by_android_hint)
            getSystemService(NotificationManager::class.java)
                .notify(STOPPED_NOTIFICATION, notification(over, hint, isOver = true))
            return false
        }
    }

    private fun notification(title: String, text: String, isOver: Boolean = false): Notification {
        val home = Intent(this, HomeScreen::class.java)
        val open = PendingIntent.getActivity(this, 0, home, PendingIntent.FLAG_IMMUTABLE)
        return Notification.Builder(this, CHANNEL)
            .setSmallIcon(R.drawable.small_icon)
            .setColor(getColor(R.color.brand))
            .setContentTitle(title)
            .setContentText(text)
            .setContentIntent(open)
            .setOngoing(!isOver)
            .setAutoCancel(isOver)
            .setShowWhen(false)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setStyle(Notification.BigTextStyle().bigText(text))
            .apply {
                if (Build.VERSION.SDK_INT >= 31) {
                    setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE)
                }
            }
            .build()
    }

    private fun runProgram() {
        val process = try {
            program.start()
        } catch (error: IOException) {
            problem = sentence(error.message.orEmpty())
            work.postDelayed(run, LONGEST_REST_MS)
            look()
            return
        }
        this.process = process
        started = SystemClock.elapsedRealtime()
        hasToldBattery = false
        thread(name = "program") {
            process.waitFor()
            work.post { ended(process) }
        }
        look()
    }

    private fun hasWorkedFor(time: Long) = SystemClock.elapsedRealtime() - started > time

    /** The program should only end when it is told to, so it starts again after a rest. */
    private fun ended(ended: Process) {
        if (ended !== process) return
        process = null
        problem = program.lastWords()
        rest = if (hasWorkedFor(LONGEST_REST_MS)) FIRST_REST_MS else minOf(rest * 2, LONGEST_REST_MS)
        work.postDelayed(run, rest)
        look()
    }

    private fun follow(intent: Intent) {
        val level = intent.getIntExtra(BatteryManager.EXTRA_LEVEL, 100)
        val scale = intent.getIntExtra(BatteryManager.EXTRA_SCALE, 100).coerceAtLeast(1)
        // A device without a battery always gets its power from elsewhere.
        val hasBattery = intent.getBooleanExtra(BatteryManager.EXTRA_PRESENT, true)
        isPluggedIn = !hasBattery || intent.getIntExtra(BatteryManager.EXTRA_PLUGGED, 0) != 0
        val now = json(
            "percent" to (level * 100 / scale).coerceIn(0, 100),
            "is_plugged_in" to isPluggedIn,
            "tenths_of_degree" to intent.getIntExtra(BatteryManager.EXTRA_TEMPERATURE, 0),
        )
        if (now.toString() == battery?.toString()) return
        battery = now
        hasToldBattery = false
        look()
    }

    /** No server runs before the program knows how the battery is. */
    private fun tellBattery() {
        val battery = battery ?: return
        if (hasToldBattery) return
        try {
            ask(json("Battery" to battery))
            hasToldBattery = true
        } catch (_: Refused) {
            // A server hasn't ended in time. It is told again soon.
        }
    }

    /** Learns how everything is, and lets the app and Android know. Comes back after a while. */
    private fun look() {
        work.removeCallbacks(look)
        if (Board.isWatched) lastWatched = SystemClock.elapsedRealtime()
        val state = try {
            tellBattery()
            State.ask(this).also { problem = null }
        } catch (error: Refused) {
            problem = error.message
            null
        } catch (_: IOException) {
            // It is only starting, or has just ended.
            null
        }
        if (state != null) follow(state)
        val problem = problem
        main.post { if (current === this) Board.update(state, problem) }
        val pause = when {
            state == null && process != null && !hasWorkedFor(START_MS) -> SOON_MS
            Board.isWatched -> OFTEN_MS
            else -> SELDOM_MS
        }
        work.postDelayed(look, pause)
    }

    private fun follow(state: State) {
        val saved = getSharedPreferences(SAVED, MODE_PRIVATE)
        if (saved.getBoolean(IS_NEEDED, false) != state.isNeeded) {
            saved.edit().putBoolean(IS_NEEDED, state.isNeeded).apply()
        }
        val idle = SystemClock.elapsedRealtime() - lastWatched
        if (!state.isNeeded && idle > PATIENCE_MS) {
            stopSelf()
            return
        }
        // Paired devices can only reach the phone while it is awake.
        if (state.running > 0 || (state.devices.isNotEmpty() && isPluggedIn)) {
            stayAwake()
        } else {
            letSleep()
        }
        val now = describe(state)
        if (now != shown) {
            shown = now
            getSystemService(NotificationManager::class.java)
                .notify(NOTIFICATION, notification(now.first, now.second))
        }
    }

    /** What the notification says. */
    private fun describe(state: State): Pair<String, String> {
        val count = { name: Int, number: Int -> resources.getQuantityString(name, number, number) }
        val isPaused = state.servers.any { it.condition == Condition.Paused }
        val connected = state.connected
        val devices = when {
            connected > 0 -> count(R.plurals.devices_connected, connected)
            state.devices.isNotEmpty() -> getString(R.string.no_device_connected)
            else -> ""
        }
        return when {
            isPaused -> getString(R.string.paused) to state.pause.orEmpty()
            state.running > 0 -> count(R.plurals.servers_running, state.running) to devices
            else -> getString(R.string.none_running) to devices
        }
    }

    // It is let go when no server is running, or when the battery is low.
    @SuppressLint("WakelockTimeout")
    private fun stayAwake() {
        if (!awake.isHeld) awake.acquire()
        if (!wifi.isHeld) wifi.acquire()
    }

    private fun letSleep() {
        if (awake.isHeld) awake.release()
        if (wifi.isHeld) wifi.release()
    }

    companion object {
        private const val CHANNEL = "status"
        private const val NOTIFICATION = 1
        private const val STOPPED_NOTIFICATION = 2
        private const val SAVED = "host"
        private const val IS_NEEDED = "is_needed"

        /** How long the program rests after it has ended by itself. */
        private const val FIRST_REST_MS = 1_000L
        private const val LONGEST_REST_MS = 60_000L

        /** How long the program may take to start, at most. */
        private const val START_MS = 30_000L

        /** How often to look: while it is starting, while someone watches, and otherwise. */
        private const val SOON_MS = 200L
        private const val OFTEN_MS = 1_500L
        private const val SELDOM_MS = 15_000L

        /** How long to go on for a user who may only have opened another app for a moment. */
        private const val PATIENCE_MS = 5 * 60_000L

        /** The one that is running. Only the main thread uses it. */
        private var current: HostService? = null

        fun start(context: Context) {
            try {
                context.startForegroundService(Intent(context, HostService::class.java))
            } catch (_: IllegalStateException) {
                // Only possible in the background. It starts when the user opens the app.
            }
        }

        /** Looks at once, because something may have changed. */
        fun look() {
            current?.run { work.post(look) }
        }

        /** Whether it has to go on after a restart of the phone. */
        fun isNeeded(context: Context) =
            context.getSharedPreferences(SAVED, MODE_PRIVATE).getBoolean(IS_NEEDED, false)
    }
}

/** Starts the servers again after the phone was restarted, or the app was updated. */
class Restart : BroadcastReceiver() {
    override fun onReceive(context: Context, intent: Intent) {
        val reasons = setOf(Intent.ACTION_BOOT_COMPLETED, Intent.ACTION_MY_PACKAGE_REPLACED)
        if (intent.action in reasons && HostService.isNeeded(context)) HostService.start(context)
    }
}
