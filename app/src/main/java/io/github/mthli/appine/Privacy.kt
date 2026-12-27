package io.github.mthli.appine

import android.content.Context

/**
 * VelaTerminal 不做隐私锁：Appine 的 Privacy 门禁在这里退化为常开。
 * 只保留 VtView 用到的 locked() 语义，始终返回 false。
 */
internal object Privacy {
    fun locked(context: Context): Boolean = false
}
