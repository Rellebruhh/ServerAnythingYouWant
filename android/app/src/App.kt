package io.github.rellebruhh.sayw

import android.app.Application
import android.content.Context
import java.io.File
import java.io.IOException

/** Notes why the app has crashed, so that its user can tell others. Nothing is sent anywhere. */
class App : Application() {
    override fun onCreate() {
        super.onCreate()
        val usual = Thread.getDefaultUncaughtExceptionHandler()
        Thread.setDefaultUncaughtExceptionHandler { thread, error ->
            try {
                note(this).writeText(error.stackTraceToString().take(MOST_CHARACTERS))
            } catch (_: IOException) {
                // Then only Android knows.
            }
            usual?.uncaughtException(thread, error)
        }
    }

    companion object {
        private const val MOST_CHARACTERS = 4000

        private fun note(context: Context) = File(context.noBackupFilesDir, "crash.txt")

        /** What has happened, if the app has crashed. */
        fun lastCrash(context: Context): String? =
            runCatching { note(context).readText() }.getOrNull()
    }
}
