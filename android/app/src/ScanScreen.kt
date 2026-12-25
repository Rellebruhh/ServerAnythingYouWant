package io.github.rellebruhh.sayw

import android.Manifest
import android.annotation.SuppressLint
import android.content.Intent
import android.content.pm.PackageManager
import android.graphics.ImageFormat
import android.hardware.camera2.CameraAccessException
import android.hardware.camera2.CameraCaptureSession
import android.hardware.camera2.CameraCharacteristics
import android.hardware.camera2.CameraDevice
import android.hardware.camera2.CameraManager
import android.media.Image
import android.media.ImageReader
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.util.Size
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import java.io.IOException

/** Looks for a pairing code with the camera. The program finds it in what the camera sees. */
class ScanScreen : Screen(R.layout.scan), SurfaceHolder.Callback {
    private val worker = HandlerThread("camera")
    private lateinit var work: Handler
    private var camera: CameraDevice? = null
    private var pictures: ImageReader? = null

    /** Which camera to use, and how large its pictures are. */
    private var choice: Pair<String, Size>? = null

    /** Where the user sees them, once it has the right size. */
    private var preview: Surface? = null

    override fun onCreate(saved: Bundle?) {
        super.onCreate(saved)
        head(getString(R.string.scan_code))
        worker.start()
        work = Handler(worker.looper)
        findViewById<SurfaceView>(R.id.preview).holder.addCallback(this)
        if (!mayUseCamera()) requestPermissions(arrayOf(Manifest.permission.CAMERA), 0)
    }

    override fun onDestroy() {
        worker.quitSafely()
        super.onDestroy()
    }

    override fun show(state: State?) = Unit

    private fun mayUseCamera() =
        checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED

    override fun onRequestPermissionsResult(
        request: Int, permissions: Array<out String>, results: IntArray,
    ) {
        super.onRequestPermissionsResult(request, permissions, results)
        if (mayUseCamera()) begin() else fail(R.string.no_camera_permission)
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        try {
            val manager = getSystemService(CameraManager::class.java)
            val cameras = manager.cameraIdList.map { it to manager.getCameraCharacteristics(it) }
            val back = cameras.find { (_, about) ->
                about[CameraCharacteristics.LENS_FACING] == CameraCharacteristics.LENS_FACING_BACK
            }
            val (id, about) = back ?: cameras.firstOrNull() ?: return fail(R.string.no_camera)
            val sizes = about[CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP]
                ?.getOutputSizes(ImageFormat.YUV_420_888).orEmpty()
            // More points take longer to look through, and don't help.
            val size = sizes.filter { it.width <= 1280 && it.height <= 960 }
                .maxByOrNull { it.width * it.height } ?: return fail(R.string.no_camera)
            choice = id to size
            shape(size, about[CameraCharacteristics.SENSOR_ORIENTATION] ?: 90)
            holder.setFixedSize(size.width, size.height)
        } catch (_: CameraAccessException) {
            fail(R.string.no_camera)
        }
    }

    override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
        val size = choice?.second ?: return
        if (width != size.width || height != size.height) return
        preview = holder.surface
        begin()
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        preview = null
        camera?.close()
        camera = null
        // Where they are looked at, because they are gone at once.
        pictures?.let { gone -> work.post { gone.close() } }
        pictures = null
    }

    /** Gives the preview the same shape as the pictures, which depends on how the phone is held. */
    private fun shape(size: Size, orientation: Int) {
        @Suppress("DEPRECATION")
        val display = if (Build.VERSION.SDK_INT >= 30) display else windowManager.defaultDisplay
        val turned = (display?.rotation ?: Surface.ROTATION_0) * 90
        val isSideways = (orientation + turned) % 180 != 0
        val view = findViewById<SurfaceView>(R.id.preview)
        val (across, down) = if (isSideways) size.height to size.width else size.width to size.height
        view.layoutParams = view.layoutParams.apply { height = view.width * down / across }
    }

    // The permission is checked first.
    @SuppressLint("MissingPermission")
    private fun begin() {
        val (id, size) = choice ?: return
        val preview = preview ?: return
        if (camera != null || !mayUseCamera()) return
        val pictures = ImageReader.newInstance(size.width, size.height, ImageFormat.YUV_420_888, 2)
        pictures.setOnImageAvailableListener({ it.acquireLatestImage()?.use(::look) }, work)
        this.pictures = pictures
        val surfaces = listOf(preview, pictures.surface)
        val ready = object : CameraDevice.StateCallback() {
            override fun onOpened(camera: CameraDevice) = onMain {
                if (this@ScanScreen.preview == null) camera.close() else {
                    this@ScanScreen.camera = camera
                    film(camera, surfaces)
                }
            }

            override fun onDisconnected(camera: CameraDevice) = camera.close()

            override fun onError(camera: CameraDevice, error: Int) {
                camera.close()
                onMain { fail(R.string.no_camera) }
            }
        }
        try {
            getSystemService(CameraManager::class.java).openCamera(id, ready, work)
        } catch (_: CameraAccessException) {
            fail(R.string.no_camera)
        }
    }

    private fun film(camera: CameraDevice, surfaces: List<Surface>) {
        val session = object : CameraCaptureSession.StateCallback() {
            override fun onConfigured(session: CameraCaptureSession) {
                try {
                    val request = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW)
                    surfaces.forEach(request::addTarget)
                    session.setRepeatingRequest(request.build(), null, work)
                } catch (_: CameraAccessException) {
                    onMain { fail(R.string.no_camera) }
                } catch (_: IllegalStateException) {
                    // The screen was closed in the meantime.
                }
            }

            override fun onConfigureFailed(session: CameraCaptureSession) =
                onMain { fail(R.string.no_camera) }
        }
        try {
            // What replaces it isn't there before Android 9.
            @Suppress("DEPRECATION")
            camera.createCaptureSession(surfaces, session, work)
        } catch (_: CameraAccessException) {
            fail(R.string.no_camera)
        }
    }

    /** Shows a picture to the program. Those that come in the meantime are skipped. */
    private fun look(picture: Image) {
        val plane = picture.planes[0]
        val (width, height) = picture.width to picture.height
        val points = ByteArray(width * height)
        for (line in 0 until height) {
            plane.buffer.position(line * plane.rowStride)
            plane.buffer.get(points, line * width, width)
        }
        val code = try {
            findCode(points, width, height)
        } catch (_: IOException) {
            // It isn't there right now.
            null
        }
        if (code != null) onMain { found(code) }
    }

    private fun findCode(points: ByteArray, width: Int, height: Int): String? =
        Talk(this).use { talk ->
            talk.say(json("FindCode" to json("width" to width, "height" to height)))
            talk.send(points.inputStream(), points.size.toLong()) {}
            talk.outcome().text
        }

    private fun found(code: String) {
        if (isFinishing) return
        setResult(RESULT_OK, Intent().putExtra(CODE, code))
        finish()
    }

    private fun fail(reason: Int) = writeOrHide(R.id.problem, getString(reason))

    companion object {
        /** What was found. */
        const val CODE = "code"
    }
}
