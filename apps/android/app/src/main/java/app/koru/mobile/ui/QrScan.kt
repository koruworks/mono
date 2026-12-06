// SPDX-License-Identifier: MPL-2.0

package app.koru.mobile.ui

import android.util.Log
import androidx.activity.compose.BackHandler
import androidx.compose.runtime.*
import androidx.compose.ui.platform.LocalContext
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import androidx.lifecycle.compose.LocalLifecycleOwner
import app.koru.mobile.services.AndroidQrScanner
import app.koru.mobile.services.scanQrCode
import app.koru.mobile.services.scannerFailureCode
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Job
import kotlinx.coroutines.TimeoutCancellationException
import kotlinx.coroutines.launch

/**
 * One scanner attempt, as the screen that started it sees it.
 *
 * [preparing] is the wait before the system scanner is on screen — the part a
 * person can still cancel from here. [failed] says the last attempt ended
 * without a code, for whatever reason; the reason goes to the log, not the
 * screen, because none of them is something a person can act on differently.
 */
internal class QrScan(
    val busy: Boolean,
    val preparing: Boolean,
    val failed: Boolean,
    val start: () -> Unit,
    val cancel: () -> Unit,
)

/**
 * Own the complete scanner attempt with this UI, so leaving the page retires
 * preparation and cannot open the scanner later from a stale callback.
 *
 * The scanner is Google's own full-screen one (`play-services-code-scanner`),
 * which is why the page draws a frame to tap rather than a live camera: Koru
 * holds no camera permission and never sees a frame.
 */
@Composable
internal fun rememberQrScan(enabled: Boolean, onScanned: (String) -> Unit): QrScan {
    val context = LocalContext.current
    val lifecycle = LocalLifecycleOwner.current.lifecycle
    val scanner = remember(context) { AndroidQrScanner(context) }
    val scope = rememberCoroutineScope()
    val deliver by rememberUpdatedState(onScanned)
    var job by remember { mutableStateOf<Job?>(null) }
    var busy by remember { mutableStateOf(false) }
    var preparing by remember { mutableStateOf(false) }
    var failed by remember { mutableStateOf(false) }
    LaunchedEffect(enabled) { if (!enabled) job?.cancel() }
    DisposableEffect(lifecycle) {
        val observer = LifecycleEventObserver { _, event ->
            // Launching the scanner itself stops this Activity too. Only retire
            // a pending preparation, not a scanner that is already on screen.
            if (event == Lifecycle.Event.ON_STOP && preparing) job?.cancel()
        }
        lifecycle.addObserver(observer)
        onDispose { lifecycle.removeObserver(observer) }
    }
    BackHandler(enabled = busy && preparing) { job?.cancel() }

    return QrScan(
        busy = busy,
        preparing = preparing,
        failed = failed,
        cancel = { job?.cancel() },
        start = start@{
            if (!enabled || busy) return@start
            busy = true
            preparing = true
            failed = false
            job = scope.launch {
                var stage = "prepare"
                Log.d("KoruMobile", "QR scanner stage=prepare outcome=started")
                try {
                    val code = scanQrCode(scanner) {
                        if (!lifecycle.currentState.isAtLeast(Lifecycle.State.STARTED)) {
                            throw CancellationException()
                        }
                        preparing = false
                        stage = "scan"
                        Log.d("KoruMobile", "QR scanner stage=scan outcome=started")
                    }
                    if (code.isNullOrBlank()) {
                        failed = true
                        Log.w("KoruMobile", "QR scanner stage=scan outcome=empty")
                    } else {
                        Log.d("KoruMobile", "QR scanner stage=scan outcome=completed")
                        deliver(code)
                    }
                } catch (_: TimeoutCancellationException) {
                    failed = true
                    Log.w("KoruMobile", "QR scanner stage=$stage outcome=timeout")
                } catch (cancelled: CancellationException) {
                    Log.d("KoruMobile", "QR scanner stage=$stage outcome=cancelled")
                    throw cancelled
                } catch (error: Exception) {
                    failed = true
                    Log.w("KoruMobile", "QR scanner stage=$stage outcome=failed code=${scannerFailureCode(error)}")
                } finally {
                    busy = false
                    preparing = false
                }
            }
        },
    )
}
