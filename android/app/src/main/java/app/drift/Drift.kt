package app.drift

import android.content.Context
import android.content.Intent
import android.media.MediaScannerConnection
import android.net.Uri
import android.net.wifi.WifiManager
import android.os.Build
import android.os.Environment
import android.os.Handler
import android.os.Looper
import android.os.ParcelFileDescriptor
import android.provider.DocumentsContract
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import android.provider.Settings
import android.system.Os
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.setValue
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

enum class TState { Request, Waiting, Xfer, Done, Failed, Declined, Cancelled }

data class FileItem(val name: String, val size: Long, val folder: String? = null)
data class Device(val id: String, val name: String, val kind: String, val drift: Boolean = false)
data class TrustedDevice(val id: String, val name: String, val auto: Boolean)
data class Notice(val title: String, val detail: String?, val lasting: Boolean = false, val action: Pair<String, () -> Unit>? = null)

class Transfer(
    val share: Long,
    val incoming: Boolean,
    peer: String,
    val files: List<FileItem>,
    pin: String?,
    val drift: Boolean = false,
    trusted: Boolean = false,
    val texts: Int = 0,
    val textKind: String? = null,
) {
    var peer by mutableStateOf(peer)
    var pin by mutableStateOf(pin)
    var trusted by mutableStateOf(trusted)
    var state by mutableStateOf(TState.Request)
    var done by mutableLongStateOf(0L)
    var total by mutableLongStateOf(files.sumOf { it.size })
    var bps by mutableFloatStateOf(0f)
    var medium by mutableStateOf<String?>(null)
    var text by mutableStateOf<String?>(null)
    var error by mutableStateOf<String?>(null)
    /** The connection mode both sides follow ([Mode.id]). */
    var mode: String? = null
    /** Waiting for another send to the same device to get off Bluetooth. */
    var queued by mutableStateOf(false)
    /** Position -> "sent" (left this phone) or "saved" (arrived), as the core reports each file. */
    val fileStates = androidx.compose.runtime.mutableStateMapOf<Int, String>()
    /** The opened files behind [files], same order; null when a folder is among them. */
    var sources: List<Uri>? = null

    fun end(i: Int) = when {
        state == TState.Done || fileStates[i] == "saved" -> FileEnd.Arrived
        // a Drift device confirms every file it saves, so there "sent" alone isn't enough
        fileStates[i] == "sent" && !confirms -> FileEnd.Sent
        else -> FileEnd.Missing
    }
    private val confirms get() = fileStates.values.any { it == "saved" }

    /** What to send again: just the files that didn't arrive, when we know which ones. */
    fun again(): Outbox? {
        val box = sent ?: return null
        val src = sources?.takeIf { it.size == files.size } ?: return box
        val left = src.filterIndexed { i, _ -> end(i) != FileEnd.Arrived }
        return if (left.isEmpty() || left.size == src.size) box else box.copy(uris = left, text = null)
    }

    /** The folder everything is in, if it's one folder. */
    private val folder: String? = files.firstOrNull()?.folder?.substringBefore('/')?.takeIf { top -> files.all { it.folder?.substringBefore('/') == top } }
    /** Outgoing: what was sent, so a failed send can be tried again without finding it again. */
    var sent: Outbox? = null
    /** When it started moving, and whether we've said it's stuck on Bluetooth. */
    var movingSince = 0L
    var warnedSlow = false
    /** On a fast link: since when it has been slow (0 = it isn't), and whether we said so. */
    var slowSince = 0L
    var warnedWeak = false
    val saved = mutableStateListOf<String>()
    val savedUris = mutableStateListOf<Uri>()
    val progress get() = if (total > 0) (done.toFloat() / total).coerceIn(0f, 1f) else 0f

    /** The title inside a sentence ("wants to share a link"); file names keep their case. */
    val phrase: String get() = if (files.size == 1 || folder != null) title else title.replaceFirstChar { it.lowercase() }

    val title: String
        get() = when {
            folder != null -> folder
            files.size == 1 -> files[0].name
            files.size > 1 -> "${files.size} files"
            textKind == "url" -> "A link"
            texts > 0 -> "Some text"
            else -> "Nothing"
        }
}

enum class Visibility { TenMinutes, Always, Trusted, Hidden }

/** How transfers travel (Settings > Connection). When two devices differ, both use the safer one. */
enum class Mode(val id: String, val label: String, val note: String) {
    Direct("direct", "Direct", "Device to device"),
    Dual("dual", "Dual", "Direct and Wi-Fi at once"),
    WifiOnly("wifi", "Wi-Fi only", "Through your router"),
}

/** App state + the core. One per process; the UI observes it (Compose state, main thread only). */
object Drift {
    private val main = Handler(Looper.getMainLooper())
    private lateinit var app: Context
    private var core: Core? = null
    private var multicast: WifiManager.MulticastLock? = null

    var name by mutableStateOf("")
    var started by mutableStateOf(false)
    var visibility by mutableStateOf(Visibility.TenMinutes)
        private set
    var visibleUntil by mutableLongStateOf(0L)
    var scanning by mutableStateOf(false)
    val devices = mutableStateListOf<Device>()
    val transfers = mutableStateListOf<Transfer>()
    var trusted by mutableStateOf(listOf<TrustedDevice>())
    var notice by mutableStateOf<Notice?>(null)
    /** Things waiting to be sent while the user picks a device (from Share or the picker). */
    var outbox by mutableStateOf<Outbox?>(null)

    /** A folder the user picked (Storage Access Framework tree); null = Download/Drift. */
    var saveTree by mutableStateOf<Uri?>(null)
        private set
    /** Show the link type (Bluetooth, Wi-Fi Direct...) in the status line and transfer screen. */
    var linkDetails by mutableStateOf(false)
        private set
    /** Ink (default), Monolith or Field, as on the desktop. */
    var look by mutableStateOf(Look.Ink)
        private set
    var mode by mutableStateOf(Mode.Direct)
        private set
    /** Compress what shrinks, with Drift devices that have it on too. */
    var compress by mutableStateOf(true)
        private set
    private val prefs get() = app.getSharedPreferences("drift", Context.MODE_PRIVATE)

    val visible get() = visibility != Visibility.Hidden
    val downloadDir: File
        get() = File(Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS), "Drift")

    fun init(ctx: Context) {
        if (core != null) return
        app = ctx.applicationContext
        // links to files from earlier sends (nothing is being sent yet)
        runCatching { File(app.cacheDir, "send").deleteRecursively() }
        name = prefs.getString("name", null)?.takeIf { it.isNotBlank() } ?: systemName()
        linkDetails = prefs.getBoolean("link_details", false)
        look = runCatching { Look.valueOf(prefs.getString("look", null) ?: "Ink") }.getOrDefault(Look.Ink)
        mode = Mode.entries.firstOrNull { it.id == prefs.getString("mode", null) } ?: Mode.Direct
        compress = prefs.getBoolean("compress", true)
        // keep the picked folder only while we still hold its permission
        saveTree = prefs.getString("save_tree", null)?.let(Uri::parse)
            ?.takeIf { u -> app.contentResolver.persistedUriPermissions.any { it.uri == u && it.isWritePermission } }
        History.load(app)
        val c = Core { e -> main.post { onEvent(e) } }
        core = c
        checkForUpdate()
        multicast = (app.getSystemService(Context.WIFI_SERVICE) as WifiManager)
            .createMulticastLock("drift-mdns").apply { setReferenceCounted(false) }
        downloadDir.mkdirs()
        val cfg = JSONObject()
            .put("device_name", name)
            .put("download_dir", downloadDir.absolutePath)
            .put("data_dir", app.filesDir.absolutePath)
            .put("mode", mode.id)
            .put("compress", compress)
            .put("version", runCatching { app.packageManager.getPackageInfo(app.packageName, 0).versionName }.getOrNull())
        DeviceKey.secretHex(app)?.let { cfg.put("device_secret", it) }
        started = c.start(cfg)
        if (started) show(
            prefs.getString("visibility", null)?.let { runCatching { Visibility.valueOf(it) }.getOrNull() }
                ?: if (prefs.getBoolean("always_visible", false)) Visibility.Always else Visibility.TenMinutes)
        else notice = Notice("Drift couldn't start", "Restart the app.", lasting = true)
    }

    private fun systemName() = Settings.Global.getString(app.contentResolver, "device_name")?.takeIf { it.isNotBlank() } ?: Build.MODEL

    // ---------------------------------------------------------------- settings

    /** What phones and PCs see. Blank = the phone's own name. */
    fun rename(n: String) {
        val v = n.trim().take(40)
        prefs.edit().putString("name", v).apply()
        name = v.ifEmpty { systemName() }
        cmd("settings", "device_name" to name)
    }

    fun useLook(l: Look) {
        look = l
        prefs.edit().putString("look", l.name).apply()
    }

    /** From the next transfer on. */
    fun useMode(m: Mode) {
        mode = m
        prefs.edit().putString("mode", m.id).apply()
        cmd("settings", "mode" to m.id)
    }

    /** From the next transfer on. */
    fun useCompression(on: Boolean) {
        compress = on
        prefs.edit().putBoolean("compress", on).apply()
        cmd("settings", "compress" to on)
    }

    fun showLinkDetails(on: Boolean) {
        linkDetails = on
        prefs.edit().putBoolean("link_details", on).apply()
    }

    /** A folder from the system picker, or null for Download/Drift. */
    fun saveInto(tree: Uri?) {
        val cr = app.contentResolver
        saveTree?.let { old -> if (old != tree) runCatching { cr.releasePersistableUriPermission(old, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION) } }
        if (tree != null) cr.takePersistableUriPermission(tree, Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_GRANT_WRITE_URI_PERMISSION)
        saveTree = tree
        prefs.edit().putString("save_tree", tree?.toString()).apply()
    }

    /** "Download/Drift", or the picked folder as the user knows it ("Documents/Work", "SD card/Drift"). */
    val saveLabel: String
        get() {
            val t = saveTree ?: return "Download/Drift"
            val id = runCatching { DocumentsContract.getTreeDocumentId(t) }.getOrNull() ?: return "Chosen folder"
            // Files' own storage: "primary:Documents/Work", or "<volume id>:<path>" on an SD card
            if (t.authority == "com.android.externalstorage.documents") {
                val (vol, path) = id.split(':', limit = 2).let { it[0] to it.getOrElse(1) { "" } }
                val root = if (vol == "primary") "" else "SD card"
                return listOf(root, path).filter { it.isNotEmpty() }.joinToString("/").ifEmpty { "Internal storage" }
            }
            // Other providers (the Downloads one gives ids like "msd:1484049"): ask for the folder's name
            val name = runCatching {
                app.contentResolver.query(DocumentsContract.buildDocumentUriUsingTree(t, id), arrayOf(DocumentsContract.Document.COLUMN_DISPLAY_NAME), null, null, null)
                    ?.use { c -> if (c.moveToFirst()) c.getString(0) else null }
            }.getOrNull() ?: return "Chosen folder"
            return if (t.authority == "com.android.providers.downloads.documents" && name != "Download") "Download/$name" else name
        }

    /**
     * The core writes into Download/Drift (it needs a real path); with a picked folder each finished file
     * then moves there through the storage framework. One local copy; a file handle from Kotlin would
     * avoid it (later).
     */
    private fun moveToTree(tree: Uri, path: String, done: (Uri?) -> Unit) = mover.execute {
        val r = runCatching {
            val f = File(path)
            val cr = app.contentResolver
            var parent = DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree))
            // a file from a folder keeps its place in it
            val inside = f.parentFile?.relativeToOrNull(downloadDir)?.invariantSeparatorsPath.orEmpty().split('/').filter { it.isNotEmpty() && it != ".." }
            var at = tree.toString()
            for (d in inside) {
                at += "/$d"
                parent = treeDirs.getOrPut(at) { DocumentsContract.createDocument(cr, parent, DocumentsContract.Document.MIME_TYPE_DIR, d) ?: error("couldn't create $d") }
            }
            val mime = MimeTypeMap.getSingleton().getMimeTypeFromExtension(f.extension.lowercase()) ?: "application/octet-stream"
            val doc = DocumentsContract.createDocument(cr, parent, mime, f.name) ?: error("couldn't create ${f.name}")
            cr.openOutputStream(doc)!!.use { out -> f.inputStream().use { it.copyTo(out, 1 shl 20) } }
            f.delete()
            // the emptied folders in Download/Drift go too (delete() leaves one that still has files)
            var dir = f.parentFile
            while (dir != null && dir != downloadDir && dir.startsWith(downloadDir) && dir.delete()) dir = dir.parentFile
            doc
        }
        r.exceptionOrNull()?.let { android.util.Log.w("Drift", "move to picked folder failed; kept in Download/Drift", it) }
        main.post { done(r.getOrNull()) }
    }

    /** One at a time: two files of one folder must not both create it. */
    private val mover = java.util.concurrent.Executors.newSingleThreadExecutor()
    /** Folders made in the picked folder by the shares still arriving. */
    private val treeDirs = java.util.concurrent.ConcurrentHashMap<String, Uri>()

    private fun cmd(c: String, vararg kv: Pair<String, Any?>) {
        val o = JSONObject().put("c", c)
        for ((k, v) in kv) o.put(k, v)
        core?.send(o)
    }

    // ---------------------------------------------------------------- visibility

    // the 10 minutes are over: back to trusted devices only, if that's what was chosen before the tile
    private val hide = Runnable { show(if (prefs.getString("visibility", null) == Visibility.Trusted.name) Visibility.Trusted else Visibility.Hidden) }

    /** [remember]: also how Drift starts next time (not when the tile makes it visible for a while). */
    fun show(v: Visibility, remember: Boolean = true) {
        visibility = v
        if (remember && v != Visibility.Hidden) prefs.edit().putString("visibility", v.name).apply()
        main.removeCallbacks(hide)
        if (v == Visibility.TenMinutes) {
            visibleUntil = System.currentTimeMillis() + 10 * 60_000
            main.postDelayed(hide, 10 * 60_000)
        } else visibleUntil = 0
        paused = false
        applyVisibility()
        frontChanged()
        VisibleService.visibilityChanged()
    }

    /** Hearing the network's announcements keeps the Wi-Fi chip awake: only while visible or looking. */
    private fun listenOnNetwork() {
        val m = multicast ?: return
        runCatching { if (scanning || (visible && !paused)) m.acquire() else m.release() }
    }

    private fun applyVisibility() {
        listenOnNetwork()
        val v = if (paused) Visibility.Hidden else visibility
        android.util.Log.i("Drift", "visibility $v (picked $visibility, in front ${DriftApp.inFront})")
        cmd("visibility", "everyone" to (v == Visibility.TenMinutes || v == Visibility.Always), "trusted" to (v == Visibility.Trusted))
    }

    /** Off the air because Drift isn't open; [visibility] is what comes back with it. */
    private var paused = false
    private val pause = object : Runnable {
        override fun run() {
            if (DriftApp.inFront || VisibleService.running || !visible || paused) return
            // Locked with Drift open: they've put the phone down to receive, so stay on (also when the lock
            // screen lights up). Someone is still being asked: wait for the answer.
            if ((leftByLocking && locked()) || transfers.any { it.state == TState.Request }) { main.postDelayed(this, 15_000); return }
            paused = true
            applyVisibility()
        }
    }

    private var leftByLocking = false
    private fun locked() = app.getSystemService(android.os.PowerManager::class.java)?.isInteractive == false ||
        app.getSystemService(android.app.KeyguardManager::class.java)?.isKeyguardLocked == true

    /**
     * Drift came to the front, or left it (or its service ended). Android soon freezes an app nobody
     * sees, but its Bluetooth advert carries on: PCs listed this phone and nothing answered. So go off the
     * air shortly after leaving, and come back with the app. The tile keeps it on, through its service.
     */
    fun frontChanged() {
        main.removeCallbacks(pause)
        if (!DriftApp.inFront) {
            leftByLocking = locked()
            // Android would freeze Drift within minutes: visible, but deaf. The service keeps it awake.
            if (leftByLocking && visible) VisibleService.holdOpen(app)
            main.postDelayed(pause, 10_000)
            return
        }
        VisibleService.releaseOpen()
        if (paused) { paused = false; applyVisibility() }
    }

    // what the core last asked of Bluetooth, to replay once permission is granted (first launch)
    private var lastListen: JSONObject? = null
    private var lastAdvert: Pair<ByteArray?, ByteArray?> = null to null

    private fun listen() {
        val e = lastListen ?: return
        val port = e.getInt("port")
        Bluetooth.listen(app, e.getString("uuid"), port, Bluetooth.hex(e.getString("token")))
        Bluetooth.listenChannel(app, port, Bluetooth.hex(e.getString("channel_token"))) { psm -> cmd("bt_channel", "psm" to psm) }
    }

    fun permissionsChanged() {
        runCatching { listen() }
        runCatching { Bluetooth.advertise(app, lastAdvert.first, lastAdvert.second) }
        if (scanning) runCatching {
            Bluetooth.stopScan(app)
            Bluetooth.startScan(app) { data, from -> cmd("ble_seen", "data" to data.joinToString("") { "%02x".format(it) }, "address" to from) }
        }
    }

    fun scan(on: Boolean) {
        if (scanning == on) return
        scanning = on
        listenOnNetwork()
        if (!on) devices.clear()
        cmd("scan", "on" to on)
        // Quick Share adverts heard over BLE go to the core (it parses them, like on Windows)
        if (on) Bluetooth.startScan(app) { data, from -> cmd("ble_seen", "data" to data.joinToString("") { "%02x".format(it) }, "address" to from) }
        else Bluetooth.stopScan(app)
    }

    // ---------------------------------------------------------------- shares

    fun respond(t: Transfer, accept: Boolean, always: Boolean = false, automatic: Boolean = false) {
        if (accept && !VisibleService.ensure(app)) {
            if (!automatic) notice = Notice("Open Drift to accept", "Android couldn't start background sharing.")
            return
        }
        cmd("respond", "share" to t.share, "accept" to accept)
        if (accept && always) { cmd("trust", "share" to t.share); t.trusted = true }
        t.state = if (accept) TState.Xfer else TState.Declined
        Notices.remove(app, t.share)
        VisibleService.transferChanged()
    }

    /**
     * Is there a newer Drift on GitHub? Looks once per launch; if so, says so and lets the user decide.
     * Update opens the APK's download in the browser and Android's installer takes it from there.
     */
    private fun checkForUpdate() = Thread {
        runCatching {
            val c = java.net.URL("https://api.github.com/repos/dan-el-7/drift/releases/latest").openConnection() as java.net.HttpURLConnection
            c.connectTimeout = 8_000; c.readTimeout = 8_000
            c.setRequestProperty("Accept", "application/vnd.github+json")
            val rel = JSONObject(c.inputStream.bufferedReader().use { it.readText() })
            val latest = rel.optString("tag_name").removePrefix("v")
            val ours = app.packageManager.getPackageInfo(app.packageName, 0).versionName ?: return@runCatching
            val apk = rel.optJSONArray("assets").items { it }.firstOrNull { it.optString("name").endsWith(".apk") }
                ?.optString("browser_download_url") ?: return@runCatching
            if (newer(latest, ours)) main.post {
                notice = Notice("Drift $latest is available", "You have $ours. Update now, or keep this version for now.", lasting = true,
                    action = "Update" to {
                        notice = null
                        runCatching { app.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(apk)).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
                    })
            }
        }
    }.start()

    /**
     * A transfer still on Bluetooth 35 s after it started moving (and big enough to matter): say why
     * once, with the fix. Usually the phone's Wi-Fi is off (Wi-Fi Direct goes with it) or its hotspot
     * is on (this phone can't run a hotspot and a Wi-Fi Direct group at once).
     */
    private fun checkStuckOnBluetooth(t: Transfer) {
        if (t.warnedSlow || t.state != TState.Xfer || t.total < 4_000_000) return
        if (t.medium != null && t.medium != "bluetooth") { t.movingSince = 0L; return }
        val now = System.currentTimeMillis()
        if (t.movingSince == 0L) { t.movingSince = now; return }
        if (t.mode == Mode.WifiOnly.id && now - t.movingSince >= 6_000) {
            // Wi-Fi only, and the network doesn't connect the two: no direct link is coming
            t.warnedSlow = true
            notice = if (mode == Mode.WifiOnly) Notice("Wi-Fi only can't connect here", "This network blocks it, so this one is on Bluetooth.",
                lasting = true, action = "Use Direct" to { notice = null; useMode(Mode.Direct) })
            else Notice("Going over Bluetooth", "${t.peer} is on Wi-Fi only, and this network blocks it.", lasting = true)
            return
        }
        if (now - t.movingSince < 35_000) return // a first Wi-Fi Direct link waits on a tap here
        t.warnedSlow = true
        val wifi = app.getSystemService(WifiManager::class.java)
        fun open(action: String) = runCatching { app.startActivity(Intent(action).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
        notice = when {
            wifi?.isWifiEnabled == false -> Notice("Wi-Fi is off", "This transfer is stuck on Bluetooth. Turn Wi-Fi on for a direct link; you don't need to join a network.",
                lasting = true, action = "Turn on" to { notice = null; open(Settings.Panel.ACTION_WIFI) })
            hotspotOn() -> Notice("Your hotspot is on", "It blocks a direct link, so this is on Bluetooth. Turn it off, or connect ${t.peer} to it.",
                lasting = true, action = "Hotspot" to { notice = null; if (open("android.settings.TETHER_SETTINGS").isFailure) open(Settings.ACTION_WIRELESS_SETTINGS) })
            else -> Notice("Still on Bluetooth", "If you're asked to connect to ${t.peer}, accept it for a direct link. Otherwise check Wi-Fi is on on both devices.", lasting = true)
        }
    }

    /** A fast link that stays slow (under 8 MB/s for 10 s, on a big enough file): usually distance. */
    private const val SLOW_LINK = "Slow link:"
    private const val WIFI_OFF = "Wi-Fi is off"
    private fun checkSlowLink(t: Transfer) {
        if (t.warnedWeak || t.state != TState.Xfer || t.total < 200_000_000) return
        val m = t.medium ?: return
        if (m == "bluetooth" || m == "reconnecting") return
        val now = System.currentTimeMillis()
        if (t.bps >= 8_000_000 || t.bps <= 0f) { t.slowSince = 0L; return }
        if (t.slowSince == 0L) { t.slowSince = now; return }
        // on Wi-Fi it's often only on its way to a direct link, which can take half a minute
        if (now - t.slowSince < if (m == "lan") 45_000 else 10_000) return
        t.warnedWeak = true
        notice = Notice(
            "$SLOW_LINK you may be too far from ${t.peer}",
            "Move the devices closer.",
            lasting = true,
        )
    }

    /** Our hotspot is up: a Wi-Fi interface with an address that isn't a Wi-Fi network we joined. */
    private fun hotspotOn(): Boolean = runCatching {
        val cm = app.getSystemService(android.net.ConnectivityManager::class.java)
        @Suppress("DEPRECATION")
        val joined = cm.allNetworks.filter { cm.getNetworkCapabilities(it)?.hasTransport(android.net.NetworkCapabilities.TRANSPORT_WIFI) == true }
            .flatMap { cm.getLinkProperties(it)?.linkAddresses.orEmpty().map { a -> a.address } }.toSet()
        java.net.NetworkInterface.getNetworkInterfaces().toList().any { ni ->
            ni.isUp && !ni.isLoopback && !ni.name.startsWith("p2p") &&
                (ni.name.startsWith("wlan") || ni.name.startsWith("ap") || ni.name.startsWith("swlan")) &&
                ni.inetAddresses.toList().any { it is java.net.Inet4Address && it !in joined }
        }
    }.getOrDefault(false)

    /**
     * Settings > Log: hand the core's log to the share sheet (email, chat, Drive...), so people can
     * report a problem without adb. It's a copy: the core keeps writing its own.
     */
    fun shareLog(ctx: Context) {
        runCatching {
            val dir = File(app.cacheDir, "logs").apply { mkdirs() }
            val out = File(dir, "drift-phone.log")
            // the sessions before this one too: people often reopen Drift before reporting a problem
            out.outputStream().use { o ->
                for (n in listOf("core.3.log", "core.2.log", "core.1.log", "core.log")) {
                    val f = File(app.filesDir, n)
                    if (!f.exists()) continue
                    o.write("===== ${if (n == "core.log") "this session" else "earlier session"}\n".toByteArray())
                    f.inputStream().use { it.copyTo(o) }
                }
            }
            val uri = androidx.core.content.FileProvider.getUriForFile(ctx, "app.drift.logs", out)
            val send = Intent(Intent.ACTION_SEND)
                .setType("text/plain")
                .putExtra(Intent.EXTRA_STREAM, uri)
                .putExtra(Intent.EXTRA_SUBJECT, "Drift log")
                .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION)
            ctx.startActivity(Intent.createChooser(send, "Share Drift log").addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
        }.onFailure { notice = Notice("Couldn't share the log", it.message) }
    }

    /** "0.2.10" > "0.2.9": compared number by number. */
    private fun newer(a: String, b: String): Boolean {
        val x = a.split('.').map { it.toIntOrNull() ?: 0 }
        val y = b.split('.').map { it.toIntOrNull() ?: 0 }
        for (i in 0 until maxOf(x.size, y.size)) {
            val d = x.getOrElse(i) { 0 } - y.getOrElse(i) { 0 }
            if (d != 0) return d > 0
        }
        return false
    }

    fun cancel(t: Transfer) = cmd("cancel", "share" to t.share)
    fun untrust(id: String) = cmd("untrust", "id" to id)

    /** Send what's in the outbox to a device. Content URIs become paths the core can open:
     *  a symlink named like the file, pointing at our open descriptor. */
    fun send(device: Device) {
        val box = outbox ?: return
        if (!VisibleService.ensure(app)) {
            notice = Notice("Couldn't start sharing", "Keep Drift open and try again.")
            return
        }
        outbox = null
        val pending = PendingSend(box)
        pendingSends.addLast(pending)
        VisibleService.transferChanged()
        if (box.folders.isNotEmpty()) notice = Notice("Reading the folder…", "The send starts in a moment.")
        // off the main thread (a folder can hold thousands of files), one send after another so they
        // reach the core in the order of [pendingSends]
        opener.execute {
            val dir = File(app.cacheDir, "send/${System.nanoTime()}").apply { mkdirs() }
            pending.dir = dir
            val paths = JSONArray()
            var tooMany = false
            fun link(uri: Uri, rawName: String?, into: File): File? {
                val pfd = runCatching { app.contentResolver.openFileDescriptor(uri, "r") }.getOrNull() ?: return null
                pending.fds += pfd
                val name = plainName(rawName, "file")
                var link = File(into, name)
                var n = 1
                while (link.exists()) link = File(into, "${name.substringBeforeLast('.')} (${n++}).${name.substringAfterLast('.', "")}".trimEnd('.'))
                return link.takeIf { runCatching { Os.symlink("/proc/self/fd/${pfd.fd}", it.absolutePath) }.isSuccess }
            }
            val opened = mutableListOf<Uri>()
            for (uri in box.uris) link(uri, displayName(uri), dir)?.let { paths.put(it.absolutePath); opened += uri }
            // a folder is rebuilt here as links; the core walks it like any other
            fun walk(tree: Uri, id: String, into: File) {
                into.mkdirs()
                val kids = DocumentsContract.buildChildDocumentsUriUsingTree(tree, id)
                val cols = arrayOf(DocumentsContract.Document.COLUMN_DOCUMENT_ID, DocumentsContract.Document.COLUMN_DISPLAY_NAME, DocumentsContract.Document.COLUMN_MIME_TYPE)
                val found = mutableListOf<Triple<String, String?, String?>>()
                runCatching { app.contentResolver.query(kids, cols, null, null, null)?.use { c -> while (c.moveToNext()) found += Triple(c.getString(0), c.getString(1), c.getString(2)) } }
                for ((kid, name, mime) in found) {
                    if (pending.fds.size >= MAX_FILES) { tooMany = true; return }
                    if (mime == DocumentsContract.Document.MIME_TYPE_DIR) walk(tree, kid, File(into, plainName(name, "folder")))
                    else link(DocumentsContract.buildDocumentUriUsingTree(tree, kid), name, into)
                }
            }
            for (tree in box.folders) {
                var into = File(dir, folderName(tree))
                var n = 1
                while (into.exists()) into = File(dir, "${folderName(tree)} (${n++})")
                walk(tree, DocumentsContract.getTreeDocumentId(tree), into)
                paths.put(into.absolutePath)
            }
            val texts = JSONArray()
            val kind = box.text?.let { if (it.startsWith("http://") || it.startsWith("https://")) "url" else "text" }
            box.text?.let { texts.put(JSONObject().put("kind", kind).put("body", it)) }
            main.post {
                pending.texts = texts.length()
                pending.kind = kind
                pending.sources = opened.takeIf { box.folders.isEmpty() }
                if (tooMany || (pending.fds.isEmpty() && texts.length() == 0)) {
                    // nothing we could open: don't send an empty share and call it done
                    pendingSends.remove(pending)
                    pending.release()
                    VisibleService.transferChanged()
                    notice = when {
                        tooMany -> Notice("That folder has too many files", "Drift can send up to $MAX_FILES at once. Send it in parts, or zip it.", lasting = true)
                        box.folders.isNotEmpty() -> Notice("Nothing to send", "There are no files Drift can read in that folder.")
                        else -> Notice("Couldn't read ${if (box.uris.size == 1) "the file" else "those files"}", "The app that shared it didn't let Drift open it. Try sharing again, or pick it with Send.")
                    }
                    return@post
                }
                cmd("send", "device" to device.id, "paths" to paths, "texts" to texts)
            }
        }
    }

    /** Every file being sent stays open; Android allows an app 32768. */
    private const val MAX_FILES = 20_000
    private val opener = java.util.concurrent.Executors.newSingleThreadExecutor()

    /** The name comes from another app: keep it a plain name inside our folder. */
    private fun plainName(raw: String?, fallback: String) =
        (raw ?: fallback).replace('/', '_').replace('\\', '_').takeUnless { it == "." || it == ".." || it.isBlank() } ?: fallback

    fun folderName(tree: Uri): String {
        val id = runCatching { DocumentsContract.getTreeDocumentId(tree) }.getOrNull() ?: return "Folder"
        val name = displayName(DocumentsContract.buildDocumentUriUsingTree(tree, id)) ?: id.substringAfterLast(':').substringAfterLast('/')
        return plainName(name, "Folder")
    }

    /** A send handed to the core, until it shows up as a transfer. Each keeps its own descriptors, closed
     *  when that send ends (one shared list closed every send's files when any one ended). */
    private class PendingSend(val box: Outbox) {
        val fds = mutableListOf<ParcelFileDescriptor>()
        var sources: List<Uri>? = null
        var texts = 0
        var kind: String? = null
        var dir: File? = null
        fun release() {
            fds.forEach { runCatching { it.close() } }
            fds.clear()
            dir?.deleteRecursively()
        }
    }

    private val pendingSends = ArrayDeque<PendingSend>()
    private val sendsByShare = HashMap<Long, PendingSend>()
    val preparingSend get() = pendingSends.isNotEmpty()
    var savingFiles = 0
        private set

    /** "Send <this>": the file's name, "3 files", "a link" or "some text" (as the desktop's heading). */
    fun outboxTitle(): String {
        val box = outbox ?: return ""
        return when {
            box.folders.size == 1 && box.uris.isEmpty() -> folderName(box.folders[0])
            box.folders.isNotEmpty() -> box.label
            box.uris.size == 1 -> displayName(box.uris[0]) ?: "1 file"
            box.uris.size > 1 -> "${box.uris.size} files"
            box.text != null && (box.text.startsWith("http://") || box.text.startsWith("https://")) -> "a link"
            else -> "some text"
        }
    }

    private fun displayName(uri: Uri): String? =
        runCatching {
            app.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { c ->
                if (c.moveToFirst()) c.getString(0) else null
            }
        }.getOrNull() ?: uri.lastPathSegment?.substringAfterLast('/')

    // ---------------------------------------------------------------- events

    private fun find(share: Long) = transfers.firstOrNull { it.share == share }

    private fun onEvent(e: JSONObject) {
        val share = e.optLong("share", -1)
        when (e.optString("t")) {
            "ready" -> {}
            "wifi_join" -> {
                val req = e.getLong("req")
                Wifi.join(app, req, e.getString("ssid"), e.getString("password")) { net, err ->
                    cmd("wifi_joined", "req" to req, "net" to net, "error" to err)
                }
            }
            "wifi_leave" -> Wifi.leave(app, e.getLong("req"))
            "p2p_host" -> {
                val req = e.getLong("req")
                if (wifiOff()) cmd("p2p_hosted", "req" to req, "error" to "Wi-Fi is off")
                else P2p.serve(app, req) { c, err ->
                    cmd("p2p_hosted", "req" to req, "ssid" to c?.ssid, "password" to c?.password,
                        "device_name" to c?.deviceName, "frequency" to c?.frequency, "error" to err)
                }
            }
            "p2p_unhost" -> P2p.unserve(app, e.getLong("req"))
            "p2p_join" -> {
                val req = e.getLong("req")
                if (wifiOff()) cmd("p2p_joined", "req" to req, "error" to "Wi-Fi is off")
                else P2p.join(app, req, e.getString("ssid"), e.getString("password"), e.optInt("frequency")) { host, ip, err ->
                    cmd("p2p_joined", "req" to req, "host" to host, "ip" to ip, "error" to err)
                }
            }
            "p2p_leave" -> P2p.leave(app, e.getLong("req"))
            "p2p_drop" -> P2p.leaveNow(app)
            "wifi_connect" -> {
                val conn = e.getLong("conn")
                Wifi.connect(e.getLong("req"), e.getString("ip"), e.getInt("port")) { fd, err ->
                    cmd("wifi_connected", "conn" to conn, "fd" to fd, "error" to err)
                }
            }
            "bt_advertise" -> {
                fun bytes(k: String) = e.optString(k).takeIf { !e.isNull(k) && it.isNotEmpty() }?.let { Bluetooth.hex(it) }
                lastAdvert = bytes("data") to bytes("long")
                Bluetooth.advertise(app, lastAdvert.first, lastAdvert.second)
            }
            "bt_listen" -> {
                lastListen = e
                listen()
            }
            "bt_connect" -> Bluetooth.connect(app, e.getString("mac"), e.optString("uuid"), e.optInt("psm"), e.getInt("port"), Bluetooth.hex(e.getString("token")))
            "warning" -> notice = Notice(e.optString("text"), e.optString("detail").ifEmpty { null }, lasting = true)
            "device_found" -> {
                val d = Device(e.getString("id"), e.optString("name"), e.optString("kind"), e.optBoolean("drift"))
                devices.removeAll { it.id == d.id }
                devices += d
            }
            "device_lost" -> devices.removeAll { it.id == e.optString("id") }
            "incoming" -> {
                val files = e.optJSONArray("files").items { fileItem(it) }
                val t = Transfer(
                    share, true, e.optString("from", "A device"), files, e.optString("pin").ifEmpty { null },
                    drift = e.optBoolean("drift"), trusted = e.optBoolean("trusted"),
                    texts = e.optInt("texts"), textKind = e.optString("text_kind").ifEmpty { null },
                )
                transfers.add(0, t)
                // Android only lets us start a foreground service from visible UI or a user action.
                if (e.optBoolean("auto") && (DriftApp.inFront || VisibleService.running)) respond(t, true, automatic = true)
                if (t.state == TState.Request) Notices.incoming(app, t)
            }
            "waiting" -> {
                val t = find(share) ?: run {
                    val p = pendingSends.removeFirstOrNull()
                    if (p != null) sendsByShare[share] = p
                    Transfer(share, false, e.optString("name"), e.optJSONArray("files").items { fileItem(it) }, null, texts = p?.texts ?: 0, textKind = p?.kind).also {
                        it.state = TState.Waiting
                        it.sent = p?.box
                        it.sources = p?.sources
                        transfers.add(0, it)
                    }
                }
                e.optString("pin").ifEmpty { null }?.let { t.pin = it }
                t.queued = e.optBoolean("queued")
                t.fileStates.clear() // starting (again): nothing has arrived on this link yet
                VisibleService.transferChanged()
            }
            "accepted" -> find(share)?.let { it.state = TState.Xfer; VisibleService.transferChanged() }
            "mode" -> find(share)?.mode = e.optString("mode")
            "medium" -> find(share)?.let {
                val m = e.optString("medium")
                if (m != it.medium) {
                    if (m != "bluetooth" && m != "reconnecting" && notice?.title == WIFI_OFF) notice = null
                    it.slowSince = 0L // judge the new link afresh, and take back what was said about the old one
                    if (it.medium != null && notice?.title?.startsWith(SLOW_LINK) == true) { notice = null; it.warnedWeak = false }
                }
                it.medium = m
            }
            "progress" -> find(share)?.let {
                it.done = e.optLong("done"); it.total = maxOf(it.total, e.optLong("total")); it.bps = e.optDouble("bps", 0.0).toFloat()
                if (it.state == TState.Waiting || it.state == TState.Request) it.state = TState.Xfer
                checkStuckOnBluetooth(it)
                checkSlowLink(it)
                VisibleService.transferChanged(progressOnly = true)
            }
            "file" -> find(share)?.let { t ->
                val i = e.optInt("index")
                if (t.fileStates[i] != "saved") t.fileStates[i] = e.optString("state")
            }
            "text" -> find(share)?.text = e.optString("text")
            "saved" -> {
                val path = e.optString("path")
                val t = find(share)
                t?.saved?.add(path)
                t?.fileStates?.set(e.optInt("index"), "saved")
                // show it in Files / Downloads, and get a content URI to open it with
                val tree = saveTree
                if (tree != null) {
                    savingFiles++
                    VisibleService.transferChanged()
                    moveToTree(tree, path) { doc ->
                        if (doc != null) t?.savedUris?.add(doc)
                        else MediaScannerConnection.scanFile(app, arrayOf(path), null) { _, uri -> if (uri != null && t != null) main.post { t.savedUris += uri } }
                        savingFiles--
                        VisibleService.transferChanged()
                    }
                }
                // show it in Files / Downloads, and get a content URI to open it with
                else MediaScannerConnection.scanFile(app, arrayOf(path), null) { _, uri -> if (uri != null && t != null) main.post { t.savedUris += uri } }
            }
            // a send that ended before it reached the other device (couldn't connect): release it and say so
            "done" -> if (find(share) == null) {
                sendsByShare.remove(share)?.release() ?: pendingSends.removeFirstOrNull()?.let { p ->
                    p.release()
                    if (e.optString("outcome") == "failed") notice = Notice("Couldn't send", e.optString("error").ifEmpty { null })
                }
                VisibleService.transferChanged()
            } else find(share)?.let { t ->
                if (notice?.title?.startsWith(SLOW_LINK) == true || notice?.title == WIFI_OFF) notice = null
                t.state = when (e.optString("outcome")) {
                    "completed" -> TState.Done
                    "declined" -> TState.Declined
                    "cancelled" -> TState.Cancelled
                    else -> TState.Failed
                }
                if (t.state == TState.Done) t.done = t.total
                t.error = e.optString("error").ifEmpty { null }
                History.add(t)
                treeDirs.clear() // the next share makes its own folders
                Notices.remove(app, t.share)
                if (!t.incoming) sendsByShare.remove(t.share)?.release()
                VisibleService.transferChanged()
            }
            "trusted" -> trusted = e.optJSONArray("devices").items { TrustedDevice(it.optString("id"), it.optString("name"), it.optBoolean("auto")) }
        }
    }

    /** No direct link without Wi-Fi: say so now, not after a minute on Bluetooth. */
    private fun wifiOff(): Boolean {
        if (app.getSystemService(WifiManager::class.java)?.isWifiEnabled != false) return false
        transfers.filter { it.state == TState.Waiting || it.state == TState.Xfer }.forEach { it.warnedSlow = true }
        notice = Notice(WIFI_OFF, "This will go over Bluetooth, which is slow. Turn Wi-Fi on and Drift switches to it.",
            lasting = true, action = "Turn on" to {
                notice = null
                runCatching { app.startActivity(Intent(Settings.Panel.ACTION_WIFI).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
                Unit
            })
        return true
    }

    private fun fileItem(o: JSONObject) = FileItem(o.optString("name"), o.optLong("size"), if (o.isNull("folder")) null else o.optString("folder").ifEmpty { null })

    private fun <T> JSONArray?.items(f: (JSONObject) -> T): List<T> =
        if (this == null) emptyList() else (0 until length()).mapNotNull { optJSONObject(it)?.let(f) }
}

/** Files and/or text to send, waiting for a device. */
data class Outbox(val uris: List<Uri>, val text: String?, val folders: List<Uri> = emptyList()) {
    val label: String
        get() = when {
            folders.isNotEmpty() -> listOfNotNull(
                if (folders.size == 1) "1 folder" else "${folders.size} folders",
                when (uris.size) { 0 -> null; 1 -> "1 file"; else -> "${uris.size} files" },
            ).joinToString(" and ")
            uris.size == 1 -> "1 file"
            uris.size > 1 -> "${uris.size} files"
            text != null && (text.startsWith("http://") || text.startsWith("https://")) -> "A link"
            else -> "Some text"
        }
}
