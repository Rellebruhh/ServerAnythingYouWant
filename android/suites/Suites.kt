package io.github.rellebruhh.sayw.suites

import android.app.Activity
import android.os.Bundle
import java.io.File
import kotlin.concurrent.thread

/**
 * Runs one of the programs in this app, with all the limits that Android sets for apps. What
 * it prints ends up in `NAME.txt`, and its exit code in `NAME.end`.
 */
class Suites : Activity() {
    override fun onCreate(state: Bundle?) {
        super.onCreate(state)
        val name = intent.getStringExtra("program") ?: return
        val arguments = intent.getStringExtra("arguments").orEmpty().split(' ')
        thread { run(name, arguments.filter { it.isNotEmpty() }) }
    }

    private fun run(name: String, arguments: List<String>) {
        val program = "${applicationInfo.nativeLibraryDir}/lib$name.so"
        val builder = ProcessBuilder(listOf(program) + arguments)
            .directory(filesDir)
            .redirectErrorStream(true)
            .redirectOutput(File(filesDir, "$name.txt"))
        val variables = mapOf("HOME" to filesDir, "TMPDIR" to cacheDir)
        variables.forEach { (variable, folder) -> builder.environment()[variable] = folder.path }
        val end = runCatching { builder.start().waitFor().toString() }
        // In one step, so that nobody reads half of it.
        val unfinished = File(filesDir, "$name.unfinished")
        unfinished.writeText(end.getOrElse { it.toString() })
        unfinished.renameTo(File(filesDir, "$name.end"))
    }
}
