package io.github.rellebruhh.sayw

import android.app.Activity
import android.content.Context
import android.content.Intent
import android.content.res.ColorStateList
import android.graphics.Canvas
import android.graphics.Paint
import android.graphics.Path
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.util.AttributeSet
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.widget.ImageView
import android.widget.SeekBar
import android.widget.TextView
import java.util.concurrent.Executors

private val workers = Executors.newCachedThreadPool()
private val mainThread = Handler(Looper.getMainLooper())

/** Does this on the main thread, where screens can be changed. */
fun onMain(what: () -> Unit) {
    mainThread.post(what)
}

/** Does something slow elsewhere, then goes on with the result on the main thread. */
fun <T> slowly(work: () -> T, then: (Result<T>) -> Unit) = workers.execute {
    val result = runCatching(work)
    onMain { then(result) }
}

/** Why something didn't work, for the user. */
fun Context.reason(error: Throwable): String =
    (error as? Refused)?.message ?: getString(R.string.unreachable)

/** A screen of the app. It shows the phone as it is now, for as long as it is visible. */
abstract class Screen(private val layout: Int) : Activity() {
    /** Shows this. Without a state, the program is only starting, or can't. */
    abstract fun show(state: State?)

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        setContentView(layout)
        if (Build.VERSION.SDK_INT >= 35) stayClearOfBars()
        val back: View? = findViewById(R.id.back)
        back?.setOnClickListener { finish() }
    }

    override fun onStart() {
        super.onStart()
        Board.begin(this)
    }

    override fun onStop() {
        Board.end(this)
        super.onStop()
    }

    /** Since Android 15, apps are drawn behind the bars of the system and the keyboard. */
    private fun stayClearOfBars() {
        if (Build.VERSION.SDK_INT < 30) return
        val content = findViewById<View>(android.R.id.content)
        content.setOnApplyWindowInsetsListener { view, insets ->
            val kinds = WindowInsets.Type.systemBars() or WindowInsets.Type.displayCutout() or
                WindowInsets.Type.ime()
            val bars = insets.getInsets(kinds)
            view.setPadding(bars.left, bars.top, bars.right, bars.bottom)
            WindowInsets.CONSUMED
        }
    }

    /** Names the screen. */
    protected fun head(text: String) {
        // Android reads it out each time.
        if (title.toString() != text) title = text
        write(R.id.title, text)
    }

    protected fun on(id: Int, click: () -> Unit) =
        findViewById<View>(id).setOnClickListener { click() }

    protected fun write(id: Int, text: String) = findViewById<TextView>(id).write(text)

    /** Shows this text, or hides its place if there is none. */
    protected fun writeOrHide(id: Int, text: String?) {
        write(id, text.orEmpty())
        show(id, text != null)
    }

    protected fun show(id: Int, isVisible: Boolean) {
        findViewById<View>(id).visibility = if (isVisible) View.VISIBLE else View.GONE
    }

    protected fun enable(id: Int, isEnabled: Boolean) {
        findViewById<View>(id).isEnabled = isEnabled
    }

    /** The same as [slowly], unless the screen is gone by then. */
    protected fun <T> slowlyHere(work: () -> T, then: (Result<T>) -> Unit) = slowly(work) {
        if (!isDestroyed) then(it)
    }

    protected fun open(screen: Class<out Screen>, name: String? = null) =
        startActivity(Intent(this, screen).putExtra(NAME, name))

    /** What the screen is about, if it was opened for one server or device. */
    protected val subject: String? get() = intent.getStringExtra(NAME)

    private companion object {
        const val NAME = "name"
    }
}

/** Only touches the view if something changes, so that nothing is read out again and again. */
fun TextView.write(text: String) {
    if (this.text.toString() != text) this.text = text
}

/** Shows one view for each item, and keeps those that are there already. */
fun <T> ViewGroup.fill(items: List<T>, layout: Int, show: (View, T) -> Unit) {
    while (childCount > items.size) removeViewAt(childCount - 1)
    items.forEachIndexed { index, item ->
        if (index == childCount) View.inflate(context, layout, this)
        show(getChildAt(index), item)
    }
}

/** Shows a server or a device in a list. */
fun View.showRow(name: String, detail: String, colour: Int, click: () -> Unit) {
    findViewById<TextView>(R.id.name).write(name)
    findViewById<TextView>(R.id.detail).write(detail)
    val dot = findViewById<ImageView>(R.id.dot)
    dot.imageTintList = ColorStateList.valueOf(context.getColor(colour))
    setOnClickListener { click() }
}

/** All RAM of the phone as one bar: in use, given to servers, still available, and kept. */
class Rail(context: Context, attributes: AttributeSet?) : View(context, attributes) {
    private var parts = emptyList<Pair<Int, Long>>()
    private val paint = Paint()
    private val outline = Path()
    private val unit = resources.displayMetrics.density

    /** Shows this. `giving` is what the user is about to give to one more server. */
    fun show(ram: Ram, servers: List<Server>, giving: Long = 0) {
        val running = servers.filter { it.condition == Condition.Running }
        var left = ram.total
        // The figures were read one after the other, so they may not fit together exactly.
        fun take(bytes: Long): Long {
            val taken = bytes.coerceIn(0L, left)
            left -= taken
            return taken
        }
        val now = ArrayList<Pair<Int, Long>>()
        now += R.color.ram_in_use to take(ram.total - ram.available - running.sumOf { it.usedBytes })
        running.mapTo(now) { R.color.ram_servers to take(it.limitBytes) }
        now += R.color.ram_servers to take(giving)
        now += R.color.ram_available to take(ram.most - giving)
        now += R.color.ram_reserved to left
        if (now != parts) {
            parts = now
            invalidate()
        }
    }

    override fun onDraw(canvas: Canvas) {
        val total = parts.sumOf { it.second }
        if (total == 0L) return
        outline.reset()
        val round = 7 * unit
        outline.addRoundRect(0f, 0f, width.toFloat(), height.toFloat(), round, round, Path.Direction.CW)
        canvas.save()
        canvas.clipPath(outline)
        var start = 0f
        for ((colour, bytes) in parts) {
            if (bytes == 0L) continue
            val end = start + width * (bytes.toFloat() / total)
            paint.color = context.getColor(colour)
            canvas.drawRect(start, 0f, end, height.toFloat(), paint)
            // A gap between it and the one before.
            if (start > 0) {
                paint.color = context.getColor(R.color.surface)
                canvas.drawRect(start - unit, 0f, start + unit, height.toFloat(), paint)
            }
            start = end
        }
        canvas.restore()
    }
}

/** Lets the user choose how much RAM a server may use. */
class RamChoice(private val view: View) {
    private val slider = view.findViewById<SeekBar>(R.id.ram_slider)
    private var state: State? = null

    /** What is chosen. */
    var bytes = 0L
        private set

    init {
        view.findViewById<View>(R.id.ram_less).setOnClickListener { choose(bytes - STEP_BYTES) }
        view.findViewById<View>(R.id.ram_more).setOnClickListener { choose(bytes + STEP_BYTES) }
        slider.setOnSeekBarChangeListener(object : SeekBar.OnSeekBarChangeListener {
            override fun onProgressChanged(slider: SeekBar, step: Int, isByUser: Boolean) {
                val least = state?.ram?.least ?: return
                if (isByUser) choose(least + step * STEP_BYTES)
            }

            override fun onStartTrackingTouch(slider: SeekBar) = Unit
            override fun onStopTrackingTouch(slider: SeekBar) = Unit
        })
    }

    /** Shows what is possible now. The first time, `first` is chosen. */
    fun show(state: State, first: Long) {
        this.state = state
        if (state.ram.most > 0) choose(if (bytes == 0L) first else bytes)
    }

    private fun choose(wanted: Long) {
        val state = state ?: return
        val ram = state.ram
        val steps = (wanted.coerceIn(ram.least, ram.most) - ram.least) / STEP_BYTES
        bytes = ram.least + steps * STEP_BYTES
        slider.max = ((ram.most - ram.least) / STEP_BYTES).toInt()
        slider.progress = steps.toInt()
        val context = view.context
        view.findViewById<TextView>(R.id.ram_amount).write(atMost(bytes))
        val available = context.getString(R.string.available, atMost(ram.most))
        view.findViewById<TextView>(R.id.ram_hint).write(available)
        view.findViewById<Rail>(R.id.ram_rail).show(ram, state.servers, bytes)
    }
}
