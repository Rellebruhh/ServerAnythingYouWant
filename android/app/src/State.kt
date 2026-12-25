package io.github.rellebruhh.sayw

import android.content.Context
import org.json.JSONObject

const val MB = 1L shl 20

/** Amounts of RAM are chosen in steps of this size. */
const val STEP_BYTES = 64 * MB

/** The phone, its servers and the paired devices, as they were a moment ago. */
class State(
    val name: String,
    /** Why no server may run now, if that is so. */
    val pause: String?,
    /** Why this phone can't host servers now, if that is so. */
    val problem: String?,
    val ram: Ram,
    val servers: List<Server>,
    val devices: List<Device>,
) {
    /** Whether something has to go on without anyone looking at it. */
    val isNeeded
        get() = devices.isNotEmpty() || servers.any { it.condition != Condition.Stopped }
    val running get() = servers.count { it.condition == Condition.Running }
    val connected get() = devices.count { it.link == Link.Connected }

    companion object {
        /** Asks the program. */
        fun ask(context: Context): State {
            val parts = context.ask("State")
            val phone = parts.first { it.kind == "Phone" }.details
            val scan = phone.getJSONObject("scan")
            return State(
                name = phone.getString("name"),
                pause = phone.textOrNull("pause")?.let(::sentence),
                problem = scan.textOrNull("problem")?.let(::sentence),
                ram = Ram.from(scan),
                servers = parts.filter { it.kind == "Server" }.map { Server.from(it.details) },
                devices = context.ask("Devices").map { Device.from(it.details) },
            )
        }
    }
}

/** The RAM of the phone, and how much of it the user can give away. */
class Ram(val total: Long, val available: Long, val least: Long, val most: Long) {
    /** What stays free for Android and other apps, given the servers that are running. */
    fun reserved(running: List<Server>): Long {
        val promised = running.sumOf { (it.limitBytes - it.usedBytes).coerceAtLeast(0) }
        return (available - promised - most).coerceAtLeast(0)
    }

    companion object {
        fun from(scan: JSONObject): Ram {
            val ram = scan.getJSONObject("ram")
            val budget = scan.optJSONObject("ram_budget") ?: JSONObject()
            return Ram(
                total = ram.getLong("total_bytes"),
                available = ram.getLong("available_bytes"),
                least = budget.optLong("min_bytes"),
                most = budget.optLong("max_bytes"),
            )
        }
    }
}

/** What a server is doing. The names are those that the program uses. */
enum class Condition { Running, Paused, NotStarted, Stopped, RanOutOfRam, Failed }

class Server(
    val name: String,
    val condition: Condition,
    /** Why it isn't running although it should, if that is known. */
    val reason: String?,
    val usedBytes: Long,
    val limitBytes: Long,
) {
    companion object {
        fun from(row: JSONObject) = Server(
            name = row.getString("name"),
            condition = Condition.valueOf(row.getString("condition")),
            reason = row.textOrNull("reason")?.let(::sentence),
            usedBytes = row.getLong("ram_used_bytes"),
            limitBytes = row.getLong("ram_bytes"),
        )
    }
}

/** Whether a paired device can be used now. */
enum class Link { Connected, NotConnected, Forgotten }

class Device(
    val name: String,
    val link: Link,
    /** Whether it may manage this phone. */
    val manages: Boolean,
    /** How long a message there and back takes, if it is connected. */
    val delayMs: Double?,
    /** The names of its servers, and whether each is running. */
    val servers: List<Pair<String, Boolean>>,
) {
    companion object {
        fun from(status: JSONObject): Device {
            val servers = status.getJSONArray("servers")
            val delay = status.optJSONObject("delay")
            return Device(
                name = status.getString("name"),
                link = Link.valueOf(status.getString("state")),
                manages = status.getBoolean("manages"),
                delayMs = delay?.let { it.getLong("secs") * 1e3 + it.getLong("nanos") / 1e6 },
                servers = List(servers.length()) { index ->
                    val server = servers.getJSONObject(index)
                    server.getString("name") to server.getBoolean("is_running")
                },
            )
        }
    }
}

/** An amount such as `2.3 GB`. It is rounded down, so it is never too much. */
fun atMost(bytes: Long): String {
    if (bytes < 1024 * MB) return "${bytes / MB} MB"
    val tenths = bytes / (1024 * MB / 10)
    return "${tenths / 10}.${tenths % 10} GB"
}

/** What is known at this moment, for all screens. Only the main thread uses it. */
object Board {
    var state: State? = null
        private set

    /** Why there is no state, if that is known. */
    var problem: String? = null
        private set
    private val screens = LinkedHashSet<Screen>()

    /** Whether someone looks at the app. Every thread can ask this. */
    @Volatile
    var isWatched = false
        private set

    fun begin(screen: Screen) {
        screens.add(screen)
        isWatched = true
        HostService.start(screen)
        HostService.look()
        screen.show(state)
    }

    fun end(screen: Screen) {
        screens.remove(screen)
        isWatched = screens.isNotEmpty()
        HostService.look()
    }

    fun update(state: State?, problem: String?) {
        this.state = state
        this.problem = problem
        screens.toList().forEach { it.show(state) }
    }
}
