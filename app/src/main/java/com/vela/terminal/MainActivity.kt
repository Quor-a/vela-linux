package com.vela.terminal

import android.annotation.SuppressLint
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Bundle
import android.view.Gravity
import android.view.View
import androidx.appcompat.app.AppCompatActivity
import androidx.core.content.edit
import androidx.core.view.isVisible
import com.google.android.material.dialog.MaterialAlertDialogBuilder
import io.github.mthli.appine.ExtraKeysView
import io.github.mthli.appine.VelaPty
import io.github.mthli.appine.showPrivate
import io.github.mthli.appine.SearchBarView
import io.github.mthli.appine.TabBarView
import io.github.mthli.appine.TabListView
import io.github.mthli.appine.TerminalLayout
import io.github.mthli.appine.VtSession
import io.github.mthli.appine.VtView

/**
 * VelaTerminal 的主界面：Appine 的 VtView 终端 UI 栈（libghostty-vt 渲染）+
 * vela 用户态内核进程（VelSession 字节流 stdio）。rootfs/发行版管理保留原逻辑（VelaBoot）。
 */
class MainActivity : AppCompatActivity() {

    private lateinit var boot: VelaBoot
    private lateinit var layout: TerminalLayout
    private val sessions = ArrayList<VtSession>()
    private var current: VtSession? = null
    private var nextId = 1
    private var fontSizeDp = 12f

    /** 设置面板切换 rootfs 时挂起：期间不新建会话。 */
    private var switchingDistro = false

    @SuppressLint("ShowToast")
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // 渲染层任何异常不得 crash 主进程：uncaught handler 兜底
        val systemHandler = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { t, e ->
            try {
                android.util.Log.e("VelaTerminal", "uncaught on ${t.name}", e)
            } catch (ignored: Throwable) {}
            systemHandler?.uncaughtException(t, e)
        }
        try {
            boot = VelaBoot(this)
            fontSizeDp = getPreferences(MODE_PRIVATE).getFloat(PREF_FONT_SIZE, 12f)
            val bootStat = try { boot.ensureRootfs() } catch (e: Throwable) { "rootfs err: $e" }

            layout = TerminalLayout(
                this,
                fontSizeDp * resources.displayMetrics.density,
                Host(),
                Bar(),
                Tabs(),
                Find(),
                Keys(),
                emptyList(),
            )
            setContentView(layout.root)
            layout.showStatus("vela v0.9.28 启动中…")

            newSession(bootStat)
            renderTabs()
        } catch (t: Throwable) {
            // 启动失败自报家门：崩溃堆栈直接弹窗（不依赖 logcat）
            val sw = java.io.StringWriter()
            t.printStackTrace(java.io.PrintWriter(sw))
            val msg = "v0.9.28 启动崩溃:\n\n${sw.toString().take(3000)}"
            android.util.Log.e("VelaTerminal", "startup crash", t)
            android.app.AlertDialog.Builder(this)
                .setTitle("启动失败")
                .setMessage(msg)
                .setPositiveButton("复制并退出") { _, _ ->
                    try {
                        val cm = getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
                        cm.setPrimaryClip(ClipData.newPlainText("crash", sw.toString()))
                    } catch (ignored: Throwable) {}
                    finish()
                }
                .setCancelable(false)
                .show()
        }
    }

    // ---- 会话 ----

    private fun newSession(bootStat: String? = null) {
        if (switchingDistro) return
        val ndir = applicationInfo.nativeLibraryDir
        val vsh = boot.rootfsDir.absolutePath + "/bin/vsh"
        val cmd = arrayOf("$ndir/libvela.so", vsh)
        val env = arrayOf(
            "VELA_ROOTFS=" + boot.rootfsDir.absolutePath,
            "HOME=/home/user",
            "PATH=/sbin:/usr/sbin:/bin:/usr/bin:/usr/local/sbin:/usr/local/bin:/data/pkgs/*/bin",
            "TERM=xterm-256color",
            "SHELL=/bin/vsh",
        )
        val banner = "[VelaTerminal v0.9.26 | libvela " +
            (try { java.io.File(ndir, "libvela.so").length().toString() + "B" } catch (e: Exception) { "?" }) +
            " | " + (bootStat ?: "rootfs OK") + "]"
        val vel = VelSession(cmd, filesDir.absolutePath, env, null, banner)
        val session = VtSession(nextId++, VelaPty(vel), Events())
        sessions.add(session)
        show(session)
    }

    private fun show(session: VtSession, keepTabList: Boolean = false) {
        if (!keepTabList) closeTabList()
        closeSearch()
        current = session
        layout.progressLine.show(session.progress, jump = true)
        layout.screen.attach(session)
        layout.screen.requestFocus()
        renderTabs()
    }

    private fun renderTabs() {
        layout.tabBar.render(sessions, current?.takeIf { it in sessions })
        if (layout.tabList.isVisible) layout.tabList.render(sessions, current?.takeIf { it in sessions })
    }

    private fun close(session: VtSession) {
        session.release()
        sessions.remove(session)
        if (current === session) {
            current = null
            layout.screen.attach(null)
            if (sessions.isNotEmpty()) show(sessions.last())
        }
        renderTabs()
    }

    private fun confirmClose(session: VtSession) {
        if (session.busy) {
            MaterialAlertDialogBuilder(this)
                .setTitle(R.string.close_tab)
                .setMessage("有一个命令正在运行，确定关闭？")
                .setPositiveButton(R.string.close_tab) { _, _ -> close(session) }
                .setNegativeButton(android.R.string.cancel, null)
                .showPrivate()
        } else {
            close(session)
        }
    }

    // ---- 发行版面板（保留原功能） ----

    private fun showDistroSettings() {
        val cur = boot.readDistro()
        val names = Array(VelaBoot.DISTROS.size) { i ->
            val d = VelaBoot.DISTROS[i]
            d[1] + "（" + d[2] + "）" + (if (d[0] == cur) "  ● 当前" else "")
        }
        MaterialAlertDialogBuilder(this)
            .setTitle("发行版设置")
            .setItems(names) { _, which ->
                val id = VelaBoot.DISTROS[which][0]
                if (id != cur) confirmDistroSwitch(id)
            }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun confirmDistroSwitch(id: String) {
        var name = id
        for (d in VelaBoot.DISTROS) if (d[0] == id) name = d[1]
        MaterialAlertDialogBuilder(this)
            .setTitle("切换到 $name？")
            .setMessage("当前 rootfs 会被删除重建，所有终端会话关闭。")
            .setPositiveButton("切换") { _, _ -> doDistroSwitch(id) }
            .setNegativeButton(android.R.string.cancel, null)
            .show()
    }

    private fun doDistroSwitch(id: String) {
        switchingDistro = true
        val dlg = MaterialAlertDialogBuilder(this)
            .setTitle("切换中").setMessage("准备…").setCancelable(false).create()
        dlg.show()
        val h = android.os.Handler(mainLooper)
        Thread {
            try {
                var cached: String? = null
                if (id != "vela") {
                    h.post { dlg.setMessage("下载中…") }
                    cached = boot.downloadDistro(id) { pct, bytes ->
                        h.post {
                            dlg.setMessage(
                                if (pct in 0..100) "下载中 $pct%（${bytes / 1000000}MB）"
                                else "下载中 ${bytes / 1000000}MB…"
                            )
                        }
                    }
                }
                val stat = boot.rebuildRootfs(id, cached)
                boot.writeDistro(id)
                h.post {
                    dlg.dismiss()
                    for (s in sessions.toTypedArray()) s.release()
                    sessions.clear()
                    current = null
                    layout.screen.attach(null)
                    switchingDistro = false
                    newSession(stat)
                    renderTabs()
                }
            } catch (e: Exception) {
                switchingDistro = false
                val msg = "切换失败: $e"
                h.post {
                    dlg.setMessage(msg)
                    dlg.setCancelable(true)
                    dlg.show()
                }
            }
        }.start()
    }

    // ---- 菜单 ----

    private fun showMenu() {
        val terminal = current?.takeIf { it.tab != 0L }
        val items = mutableListOf<Pair<String, () -> Unit>>(
            getString(R.string.find) to { openSearch() },
            getString(R.string.clear_screen) to { terminal?.clear() },
            getString(R.string.reset_terminal) to { terminal?.reset() },
            "选择全部" to {
                val tab = current?.tab ?: 0L
                if (tab != 0L && io.github.mthli.appine.VtNative.selectAll(tab)) {
                    val text = io.github.mthli.appine.VtNative.copy(tab)
                    if (!text.isNullOrEmpty()) {
                        getSystemService(ClipboardManager::class.java).setPrimaryClip(
                            ClipData.newPlainText("vela", text)
                        )
                        android.widget.Toast.makeText(this, R.string.copy, android.widget.Toast.LENGTH_SHORT).show()
                    }
                }
            },
            "发行版设置" to { showDistroSettings() },
            getString(R.string.new_tab) to { newSession() },
        )
        val labels = items.map { it.first }.toTypedArray()
        MaterialAlertDialogBuilder(this)
            .setTitle(R.string.more_options)
            .setItems(labels) { _, which ->
                val session = current
                if (session != null || which == items.size - 1) {
                    try { items[which].second.invoke() } catch (e: Throwable) {
                        android.util.Log.e("VelaTerminal", "menu item", e)
                    }
                }
            }
            .showPrivate()
    }

    // ---- 搜索 ----

    private fun openSearch() {
        layout.tabBar.visibility = View.GONE
        layout.searchBar.open()
    }

    private fun closeSearch() {
        if (!layout.searchBar.isVisible) return
        layout.searchBar.isVisible = false
        layout.screen.endSearch()
        layout.tabBar.visibility = View.VISIBLE
        layout.screen.requestFocus()
    }

    private fun toggleTabList() {
        if (layout.tabList.isVisible) {
            closeTabList()
            return
        }
        if (sessions.isEmpty()) return
        layout.tabList.open(sessions, current)
        layout.updateTabListControls()
    }

    private fun closeTabList() {
        if (!layout.tabList.isVisible) return
        layout.tabList.close()
        layout.updateTabListControls()
        layout.screen.requestFocus()
    }

    // ---- targets ----

    private inner class Host : VtView.Host {
        override fun onGrid(cols: Int, rows: Int, cellWidth: Int, cellHeight: Int) {
            val session = current ?: return
            session.start(cols, rows, cellWidth, cellHeight)
            layout.showTerminal()
        }

        override fun onInput(data: ByteArray) {
            val session = current ?: return
            if (session.isRunning) {
                session.write(data)
            } else if (data.any { it == '\r'.code.toByte() || it == '\n'.code.toByte() }) {
                close(session)
            }
        }

        override fun onFocus(session: VtSession, data: ByteArray) {
            if (session.isRunning) session.write(data)
        }

        override fun onZoom(fontPx: Int) {
            fontSizeDp = fontPx / resources.displayMetrics.density
            getPreferences(MODE_PRIVATE).edit { putFloat(PREF_FONT_SIZE, fontSizeDp) }
        }

        override val ctrl: Boolean get() = layout.keys.ctrl
        override val alt: Boolean get() = layout.keys.alt
        override val shift: Boolean get() = layout.keys.shift

        override fun modifiersUsed() = layout.keys.modifiersUsed()

        override fun onSearchCount(total: Int, selected: Int) = layout.searchBar.setCount(total, selected)

        override fun onLink(uri: String) {
            try {
                startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(uri)))
            } catch (e: Throwable) {
                android.widget.Toast.makeText(this@MainActivity, uri, android.widget.Toast.LENGTH_SHORT).show()
            }
        }
    }

    private inner class Bar : TabBarView.Target {
        override fun listTabs() = toggleTabList()
        override fun show(session: VtSession) = this@MainActivity.show(session)
        override fun closeCurrent() {
            closeTabList()
            current?.let(::confirmClose)
        }
        override fun newTab() = newSession()
        override fun importFiles() {
            closeTabList()
            android.widget.Toast.makeText(this@MainActivity, R.string.import_files, android.widget.Toast.LENGTH_SHORT).show()
        }
        override fun menu(anchor: View) = showMenu()
    }

    private inner class Tabs : TabListView.Target {
        override fun show(session: VtSession) = this@MainActivity.show(session)
        override fun close(session: VtSession) = confirmClose(session)
        override fun dismiss() = closeTabList()
    }

    private inner class Find : SearchBarView.Target {
        override fun search(needle: String) = layout.screen.search(needle)
        override fun step(older: Boolean) = layout.screen.searchStep(older)
        override fun close() = closeSearch()
    }

    private inner class Keys : ExtraKeysView.Target {
        override fun key(keyCode: Int) {
            if (layout.searchBar.hasInputFocus) {
                layout.searchBar.extraKey(keyCode, layout.keys.ctrl, layout.keys.alt, layout.keys.shift)
                layout.keys.modifiersUsed()
            } else {
                layout.screen.press(keyCode)
            }
        }

        override fun text(text: String) {
            if (layout.searchBar.hasInputFocus) {
                layout.searchBar.extraText(text, layout.keys.ctrl, layout.keys.alt)
                layout.keys.modifiersUsed()
            } else {
                layout.screen.type(text)
            }
        }

        override fun notice(text: String) {
            android.widget.Toast.makeText(this@MainActivity, text, android.widget.Toast.LENGTH_SHORT).show()
        }
    }

    private inner class Events : VtSession.Events {
        override fun onStarted(session: VtSession) = renderTabs()
        override fun onTitleChanged(session: VtSession) = renderTabs()
        override fun onStatusChanged(session: VtSession) {
            if (session === current) {
                layout.progressLine.show(session.progress)
                layout.tabBar.refreshStatus()
            }
            renderTabs()
        }
        override fun onFinished(session: VtSession) = renderTabs()
    }

    override fun onDestroy() {
        super.onDestroy()
        for (s in sessions) s.release()
        sessions.clear()
    }

    companion object {
        private const val PREF_FONT_SIZE = "font_size_dp"
    }
}
