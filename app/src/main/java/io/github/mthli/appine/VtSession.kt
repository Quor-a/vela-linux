package io.github.mthli.appine
import com.vela.terminal.R

import android.os.Handler
import android.os.Looper
import com.vela.terminal.VelSession
import java.util.concurrent.ExecutorService
import java.util.concurrent.Executors
import java.util.concurrent.RejectedExecutionException
import java.util.concurrent.atomic.AtomicBoolean
import kotlin.concurrent.thread
import kotlin.math.abs

/**
 * A terminal tab for VelaTerminal: one vela process (its stdio is the terminal's byte stream,
 * [VelaPty]) and its libghostty-vt terminal. Adapted from Appine's VtSession: the appine kernel
 * console is replaced by VelSession's buffered byte stream, which a feeder thread moves into the
 * native terminal through `VtNative.feed` while the native pump turns it into frames and
 * callbacks.
 */
internal class VtSession(
    /** Names the tab; never reused within one run of the app. */
    val id: Int,
    /** The vela process this tab's bytes flow through. */
    private val pty: VelaPty,
    private val events: Events,
) {

    /** What the activity hears about (main thread). */
    interface Events {
        fun onStarted(session: VtSession) {}
        fun onTitleChanged(session: VtSession)
        fun onBell(session: VtSession) {}
        fun onClipboard(session: VtSession, text: String?) {}
        fun onNotification(session: VtSession, title: String, body: String) {}
        fun onClipboardRead(session: VtSession) {}
        fun onStatusChanged(session: VtSession)
        fun onCommandFinished(session: VtSession, exitCode: Int?, millis: Long) {}
        fun onTmuxDetached(session: VtSession) {}
        fun onFinished(session: VtSession)
    }

    /** A progress report (OSC 9;4): [state] one of the `PROGRESS_` constants, [percent] 0-100 or -1. */
    data class Progress(val state: Int, val percent: Int)

    /** A program status record (OSC 7501). */
    data class Status(val id: String, val state: Int, val kind: Int, val percent: Int, val title: String, val message: String)

    /** The terminal ([VtNative]), 0 until [start] created it. */
    @Volatile
    var tab = 0L
        private set

    /** The view showing this tab, if any; read on the pump thread. */
    @Volatile
    var view: VtView? = null

    private val main = Handler(Looper.getMainLooper())
    private var started = false
    private var released = false
    private var exit: Int? = null
    private val hungUp = AtomicBoolean()
    private var writer: ExecutorService? = null

    /** A notice to show before the shell's output. */
    private var pending: ByteArray? = null

    private var cursorStyle = VtNative.CURSOR_BLOCK
    private var cursorBlink = true
    private var lightTheme = false

    private var cols = 0
    private var rows = 0
    private var cellWidth = 0
    private var cellHeight = 0

    @Volatile
    private var lastTranscript: String? = null

    /** The title a program set (OSC 0/2); null when none. */
    val title: String? get() = if (tab == 0L) null else VtNative.title(tab)

    /** True until the shell has exited (also before it starts). */
    val isRunning: Boolean get() = exit == null

    /** Whether closing the tab would interrupt a running command. */
    val busy: Boolean get() = isRunning && tab != 0L && VtNative.busy(tab)

    /** The last progress report (OSC 9;4); null when there is none or it was removed. */
    var progress: Progress? = null
        private set

    /** The program status record most in need of the user (OSC 7501), null when there is none. */
    var status: Status? = null
        private set

    private val records = LinkedHashMap<String, Status>()

    /** Status reports taken on the pump thread and not applied yet ([onStatus]). */
    private val reports = ArrayList<Status>()

    val clipboardReads = ClipboardReads(
        schedule = { timeout, delay -> main.postDelayed(timeout, delay) },
        cancelTimeout = main::removeCallbacks,
        reply = ::write,
    )

    private val dropProgress = Runnable { setProgress(null) }

    /** Plain text of the primary screen and its scrollback, as much of its end as saving keeps. */
    fun takeTranscript(): String? {
        val t = tab
        if (t == 0L) return null
        VtNative.transcript(t)?.let {
            val trimmed = it.takeLast(MAX_TRANSCRIPT)
            lastTranscript = trimmed
            return trimmed
        }
        return lastTranscript.orEmpty()
    }

    /** A snapshot of the whole terminal for saving the tab; null when nothing changed. */
    fun takeSnapshot(): ByteArray? {
        val t = tab
        return if (t == 0L) null else VtNative.snapshot(t)
    }

    /** The cursor's default [style] and whether it [blink]s. */
    fun setCursor(style: Int, blink: Boolean) {
        cursorStyle = style
        cursorBlink = blink
        if (tab == 0L) return
        VtNative.setCursor(tab, style, blink)
        view?.invalidate()
    }

    /** Applies the terminal's light or dark theme. */
    fun setTheme(light: Boolean) {
        val changed = lightTheme != light
        lightTheme = light
        if (tab == 0L || !changed) return
        val replies = VtNative.setTheme(tab, light)
        if (replies != null && replies.isNotEmpty()) write(replies)
        view?.invalidate()
    }

    /** Shows [text] before the shell's output, as a yellow line once the terminal exists. */
    fun showMessage(text: String): Boolean {
        if (tab == 0L) {
            if (started) return false
            pending = (pending ?: ByteArray(0)) + "\u001b[33m$text\u001b[0m\r\n".toByteArray()
            return true
        }
        val shown = VtNative.message(tab, text)
        if (shown) view?.invalidate()
        return shown
    }

    /**
     * Creates the terminal, shows what was pending, and starts the pump, feeder and waiter
     * threads. Only the first call does anything.
     */
    fun start(cols: Int, rows: Int, cellWidth: Int, cellHeight: Int) {
        if (started || released || hungUp.get()) return
        started = true
        val t = try {
            createTerminal(cols, rows, cellWidth, cellHeight)
        } catch (e: Throwable) {
            0L
        }
        if (t == 0L) {
            hangUp()
            exited(127)
            return
        }
        tab = t
        events.onStarted(this)
        VtNative.setTheme(t, lightTheme)
        VtNative.setCursor(t, cursorStyle, cursorBlink)
        this.cols = cols
        this.rows = rows
        this.cellWidth = cellWidth
        this.cellHeight = cellHeight
        pending?.let { VtNative.print(t, it) }
        pending = null
        writer = Executors.newSingleThreadExecutor { Thread(it, "vt-writer") }
        // The pump: blocks in native until the stream ends (or the tab is destroyed)
        val pump = thread(name = "vt-pump") { VtNative.pump(t, this) }
        // The feeder: vela's buffered output -> the native terminal's queue
        thread(name = "vt-feed") {
            val buf = ByteArray(64 * 1024)
            while (!hungUp.get() && tab == t) {
                val n = try { pty.vel.take(buf) } catch (e: Throwable) { -1 }
                if (n > 0) VtNative.feed(t, buf.copyOf(n))
                if (pty.vel.ended) {
                    // Everything buffered has been taken; end the stream
                    VtNative.endOfStream(t)
                    break
                }
                if (n < 0) { VtNative.endOfStream(t); break }
            }
        }
        thread(name = "vt-waiter") {
            val code = pty.waitFor()
            pump.join(500)
            main.post { exited(code) }
        }
        view?.onStarted()
    }

    private fun createTerminal(cols: Int, rows: Int, cellWidth: Int, cellHeight: Int): Long =
        VtNative.create(0L, 0, cols, rows, cellWidth, cellHeight)

    /** From the native pump, on the pump thread: the screen changed since the last frame. */
    @Suppress("unused")
    fun onOutput() {
        view?.postInvalidateOnAnimation()
    }

    /** From the native pump, on the pump thread: a program set the title. */
    @Suppress("unused")
    fun onTitle() {
        main.post { if (!released) events.onTitleChanged(this) }
    }

    /** From the native pump, on the pump thread: a program rang the bell. */
    @Suppress("unused")
    fun onBell() {
        main.post { if (!released) events.onBell(this) }
    }

    /** From the native pump, on the pump thread: a program wrote the clipboard (null clears it). */
    @Suppress("unused")
    fun onClipboard(text: String?) {
        main.post { if (!released) events.onClipboard(this, text) }
    }

    /** From the native pump, on the pump thread: a program asked for a notification. */
    @Suppress("unused")
    fun onNotification(title: String, body: String) {
        main.post { if (!released) events.onNotification(this, title, body) }
    }

    /** Invalidate queued replies on the pump thread. */
    @Suppress("unused")
    fun onClipboardReset(generation: Long) {
        clipboardReads.observeNativeGeneration(generation)
        main.post { if (!released) clipboardReads.resetTo(generation) }
    }

    /** From the native pump, on the pump thread: programs asked to read the clipboard. */
    @Suppress("unused")
    fun onClipboardRead(kind: Int, count: Int, generation: Long) {
        if (clipboardReads.isStale(generation)) return
        main.post {
            if (released || !isRunning) return@post
            if (clipboardReads.enqueue(kind.toChar(), count, generation)) events.onClipboardRead(this)
        }
    }

    fun onClipboardRead(kind: Int, count: Int) = onClipboardRead(kind, count, clipboardReads.currentNativeGeneration)

    fun answerClipboardRead(text: String?) = clipboardReads.answer(text)

    /** From the native pump, on the pump thread: a program reported its progress (OSC 9;4). */
    @Suppress("unused")
    fun onProgress(state: Int, percent: Int) {
        main.post {
            if (!released && isRunning) setProgress(if (state == PROGRESS_REMOVE) null else Progress(state, percent))
        }
    }

    private fun setProgress(p: Progress?) {
        main.removeCallbacks(dropProgress)
        if (p != null) main.postDelayed(dropProgress, PROGRESS_TIMEOUT_MS)
        if (p == progress) return
        progress = p
        events.onStatusChanged(this)
    }

    /** From the native pump, on the pump thread: a program status report (OSC 7501). */
    @Suppress("unused")
    fun onStatus(state: Int, kind: Int, percent: Int, id: String, title: String, message: String) {
        val report = Status(id, state, kind, percent, withoutDirectionControls(title), withoutDirectionControls(message))
        val first = synchronized(reports) {
            reports.add(report)
            reports.size == 1
        }
        if (first) main.post(::applyReports)
    }

    private fun applyReports() {
        val taken = synchronized(reports) { reports.toList().also { reports.clear() } }
        if (released || !isRunning) return
        for (r in taken) {
            if (r.state == STATUS_EXPIRE_TRANSIENT) {
                records.values.removeAll { it.state != STATUS_DONE && it.state != STATUS_ERROR }
                continue
            }
            if (r.state == STATUS_CLEAR) {
                if (r.id.isEmpty()) records.clear() else records.keys.removeAll { it == r.id || it.startsWith(r.id + "/") }
                continue
            }
            records.remove(r.id)
            records[r.id] = r
            if (records.size > MAX_STATUS_RECORDS) records.remove(records.keys.first())
        }
        updateStatus()
    }

    private fun updateStatus() {
        var top: Status? = null
        for (r in records.values) {
            if (top == null || urgency(r.state) >= urgency(top.state)) top = r
        }
        if (top == status) return
        status = top
        events.onStatusChanged(this)
    }

    /** The user has seen the tab: its done and error records go. */
    fun statusSeen() {
        if (records.values.removeAll { it.state == STATUS_DONE || it.state == STATUS_ERROR }) updateStatus()
    }

    /** From the native pump: the program that reported progress or a status gave the terminal back. */
    @Suppress("unused")
    fun onForeground() {
        onProgress(PROGRESS_REMOVE, -1)
        onStatus(STATUS_EXPIRE_TRANSIENT, 0, -1, "", "", "")
    }

    /** From the native pump: the shell's prompt marks saw a command finish. */
    @Suppress("unused")
    fun onCommandFinished(hasExit: Boolean, exit: Int, millis: Long) {
        main.post { if (!released) events.onCommandFinished(this, exit.takeIf { hasExit }, millis) }
    }

    /** From the native pump: tmux's control mode ended. */
    @Suppress("unused")
    fun onTmuxDetached() {
        main.post { if (!released) events.onTmuxDetached(this) }
    }

    /** The grid changed: the terminal reflows and a mode-2048 program gets a size report. */
    fun resize(cols: Int, rows: Int, cellWidth: Int, cellHeight: Int) {
        if (tab == 0L) return
        if (cols == this.cols && rows == this.rows && cellWidth == this.cellWidth && cellHeight == this.cellHeight) return
        this.cols = cols
        this.rows = rows
        this.cellWidth = cellWidth
        this.cellHeight = cellHeight
        val replies = VtNative.resize(tab, cols, rows, cellWidth, cellHeight)
        if (replies != null && replies.isNotEmpty()) write(replies)
    }

    /** Input for the program, written on the tab's writer thread; dropped once the shell exited. */
    fun write(data: ByteArray) = write(data, null)

    private fun write(data: ByteArray, clipboardToken: ClipboardReads.Token?) {
        val w = writer ?: return
        if (!isRunning || hungUp.get()) return
        try {
            w.execute {
                if (clipboardToken != null && !clipboardReads.isCurrent(clipboardToken)) return@execute
                if (!hungUp.get()) pty.vel.writeBytes(data)
            }
        } catch (_: RejectedExecutionException) {
        }
    }

    /** Clears the screen and the scrollback as Ghostty's clear_screen does. */
    fun clear() {
        if (tab == 0L) return
        when (VtNative.clear(tab)) {
            -1 -> return
            1 -> write(FORM_FEED)
        }
        view?.invalidate()
    }

    /** Resets the terminal as Ghostty's reset does; also drops progress and status state. */
    fun reset() {
        clipboardReads.clear()
        if (tab == 0L || released) return
        val reset = VtNative.reset(tab)
        clipboardReads.resetTo(abs(reset))
        if (reset > 0L) write(FORM_FEED)
        clearStatus()
        view?.invalidate()
        events.onTitleChanged(this)
    }

    private fun clearStatus() {
        main.removeCallbacks(dropProgress)
        synchronized(reports) { reports.clear() }
        val had = progress != null || status != null
        progress = null
        records.clear()
        status = null
        if (had) events.onStatusChanged(this)
    }

    private fun exited(code: Int) {
        if (exit != null) return
        exit = code
        clipboardReads.clear()
        hangUp()
        writer?.shutdownNow()
        if (released) {
            main.removeCallbacks(dropProgress)
            return
        }
        clearStatus()
        if (tab != 0L) {
            val reason = when {
                code > 0 -> " (code $code)"
                code < 0 -> " (signal ${-code})"
                else -> ""
            }
            VtNative.print(tab, "\r\n[Process completed$reason - press Enter]".toByteArray())
            view?.invalidate()
        }
        events.onFinished(this)
    }

    /** The tab is closed: hang up and free the terminal. */
    fun release() {
        if (released) return
        released = true
        clipboardReads.clear()
        finishIfRunning()
        writer?.shutdownNow()
        main.removeCallbacks(dropProgress)
        if (tab != 0L) VtNative.destroy(tab)
    }

    fun finishIfRunning() {
        if (isRunning) hangUp()
    }

    private fun hangUp() {
        if (hungUp.compareAndSet(false, true)) {
            writer?.shutdownNow()
            pty.close()
        }
    }

    companion object {
        // libghostty-vt's GhosttyTerminalProgressState (OSC 9;4)
        const val PROGRESS_REMOVE = 0
        const val PROGRESS_SET = 1
        const val PROGRESS_ERROR = 2
        const val PROGRESS_INDETERMINATE = 3
        const val PROGRESS_PAUSE = 4

        // libghostty-vt's GhosttyProgramStatusState (OSC 7501)
        const val STATUS_IDLE = 0
        const val STATUS_WORKING = 1
        const val STATUS_DONE = 2
        const val STATUS_BLOCKED = 3
        const val STATUS_ERROR = 4
        const val STATUS_CLEAR = 5
        private const val STATUS_EXPIRE_TRANSIENT = 255

        const val KIND_NONE = 0
        const val KIND_PERMISSION = 1
        const val KIND_QUESTION = 2
        const val KIND_AUTH = 3

        private val FORM_FEED = byteArrayOf(0x0c)

        private const val PROGRESS_TIMEOUT_MS = 15_000L
        private const val MAX_STATUS_RECORDS = 64
        private const val MAX_TRANSCRIPT = 256 * 1024

        fun describe(context: android.content.Context, status: Status): String = context.getString(
            when (status.state) {
                STATUS_BLOCKED -> when (status.kind) {
                    KIND_PERMISSION -> R.string.status_permission
                    KIND_QUESTION -> R.string.status_question
                    KIND_AUTH -> R.string.status_auth
                    else -> R.string.status_blocked
                }
                STATUS_DONE -> R.string.status_done
                STATUS_ERROR -> R.string.status_error
                STATUS_WORKING -> R.string.status_working
                else -> R.string.status_idle
            },
        )

        private fun urgency(state: Int) = when (state) {
            STATUS_BLOCKED -> 4
            STATUS_ERROR -> 3
            STATUS_DONE -> 2
            STATUS_WORKING -> 1
            else -> 0
        }

        private fun withoutDirectionControls(text: String) = text.filterNot {
            it in '‪'..'‮' || it in '⁦'..'⁩' || it == '‎' || it == '‏' || it == '؜'
        }
    }
}

/**
 * The vela process behind a tab: its [VelSession] byte stream, wrapped for [VtSession] in the
 * shape Appine's ConsolePty had.
 */
public class VelaPty(val vel: VelSession) {
    val login = "vela"

    /** The process is started by [VelSession] itself; nothing to do here. */
    fun start(cols: Int, rows: Int) {}

    fun waitFor(): Int = vel.waitFor()

    fun close() {
        vel.destroy()
    }
}
