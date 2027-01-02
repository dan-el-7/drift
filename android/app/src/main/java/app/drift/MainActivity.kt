package app.drift

import android.Manifest
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.core.content.IntentCompat

class MainActivity : ComponentActivity() {
    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        enableEdgeToEdge()
        Drift.init(this)
        requestPermissions(
            listOfNotNull(
                // Android 12: Wi-Fi Direct is behind the location permission there
                Manifest.permission.ACCESS_FINE_LOCATION.takeIf { Build.VERSION.SDK_INT < 33 },
                Manifest.permission.ACCESS_COARSE_LOCATION.takeIf { Build.VERSION.SDK_INT < 33 },
                Manifest.permission.POST_NOTIFICATIONS,
                Manifest.permission.BLUETOOTH_SCAN,
                Manifest.permission.BLUETOOTH_CONNECT,
                Manifest.permission.BLUETOOTH_ADVERTISE,
                Manifest.permission.NEARBY_WIFI_DEVICES,
                "android.permission.ACCESS_LOCAL_NETWORK",
            ).toTypedArray(), 1,
        )
        takeShare(intent)
        setContent { DriftUi() }
    }

    // The core starts before these are answered (first launch): Bluetooth listening, advertising and
    // scanning failed then, so start them now.
    override fun onRequestPermissionsResult(requestCode: Int, permissions: Array<String>, grantResults: IntArray) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults)
        Drift.permissionsChanged()
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        takeShare(intent)
    }

    /** "Share > Drift" from another app: hold the items and look for devices. */
    private fun takeShare(i: Intent?) {
        if (i == null) return
        val uris = when (i.action) {
            Intent.ACTION_SEND -> listOfNotNull(IntentCompat.getParcelableExtra(i, Intent.EXTRA_STREAM, Uri::class.java))
            Intent.ACTION_SEND_MULTIPLE -> IntentCompat.getParcelableArrayListExtra(i, Intent.EXTRA_STREAM, Uri::class.java).orEmpty()
            // "Open with" from apps that offer no Share: send the file instead of opening it
            Intent.ACTION_VIEW -> listOfNotNull(i.data)
            else -> return
        // a path ("file:") is opened as Drift, so another app could name Drift's own files; this way Android checks
        }.filter { it.scheme == "content" }
        val text = if (uris.isEmpty()) i.getStringExtra(Intent.EXTRA_TEXT) else null
        if (uris.isEmpty() && text == null) return
        hideRunning()
        Drift.outbox = Outbox(uris, text)
        Drift.scan(true)
    }
}
