package app.drift

import android.annotation.SuppressLint
import android.content.Context
import android.net.wifi.WifiManager
import android.net.wifi.WpsInfo
import android.net.wifi.p2p.WifiP2pConfig
import android.net.wifi.p2p.WifiP2pManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log

/**
 * Wi-Fi Direct for the core. The phone hosts a group that PCs and other phones join ([serve]), or joins one
 * another phone hosts ([join]); either way it keeps its own Wi-Fi.
 */
@SuppressLint("MissingPermission") // NEARBY_WIFI_DEVICES, asked for in MainActivity
object P2p {
    private const val TAG = "Drift.P2p"
    private val main = Handler(Looper.getMainLooper())

    // ---------------------------------------------------------------- hosting

    /**
     * The phone hosts a Wi-Fi Direct group for a transfer (NOTES.md, "phone hosts, PC joins"): on p2p0,
     * so the phone keeps its Wi-Fi, on that Wi-Fi's own channel when it may be ([homeChannel]). It is a *saved* group with
     * a name and passphrase fixed per install: Android asks the user the first time a device joins,
     * and lets a device that joined before back in without asking, as long as the group stays the same.
     * Several transfers may share it; it ends when the last one lets go ([unserve]).
     */
    class Creds(val ssid: String, val password: String, val deviceName: String?, val frequency: Int)

    private var hostCh: WifiP2pManager.Channel? = null
    private val serving = mutableSetOf<Long>()
    private var listenWatch: Runnable? = null
    /** Our group is being started: nothing else may be asked of Wi-Fi Direct until it's there. */
    private var starting = false

    /** Name and passphrase for our saved group, made once per install. */
    private fun groupCreds(ctx: Context): Pair<String, String> {
        val prefs = ctx.getSharedPreferences("drift", Context.MODE_PRIVATE)
        val abc = "ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789"
        val rnd = java.security.SecureRandom()
        fun pick(n: Int) = (1..n).map { abc[rnd.nextInt(abc.length)] }.joinToString("")
        val name = prefs.getString("p2p_ssid", null) ?: "DIRECT-${pick(2)}-Drift".also { prefs.edit().putString("p2p_ssid", it).apply() }
        val pass = prefs.getString("p2p_pass", null) ?: pick(20).also { prefs.edit().putString("p2p_pass", it).apply() }
        return name to pass
    }

    /**
     * The channel (MHz) of the phone's own Wi-Fi, if a group may run there: 5 GHz without radar. One channel for
     * both, or the radio keeps switching between them and both suffer (30 Dec 2026: group on 5240, Wi-Fi on 5220,
     * and the phone's own Wi-Fi went dead).
     */
    private fun homeChannel(ctx: Context): Int? {
        @Suppress("DEPRECATION") // the replacement needs a network callback; the channel isn't hidden here
        val f = ctx.getSystemService(WifiManager::class.java)?.connectionInfo?.frequency ?: return null
        return f.takeIf { it in 5180..5240 || it in 5745..5825 }
    }

    /**
     * Android keeps a group up when the app that made it is killed, and the phone goes on hosting for nobody.
     * Called as the app starts: nothing of ours can be in use yet.
     */
    fun closeLeftover(ctx: Context) {
        val ssid = ctx.getSharedPreferences("drift", Context.MODE_PRIVATE).getString("p2p_ssid", null)
        val mgr = ctx.getSystemService(WifiP2pManager::class.java) ?: return
        val ch = hostCh ?: mgr.initialize(ctx, Looper.getMainLooper(), null)?.also { hostCh = it } ?: return
        runCatching { // without the permission there's nothing to see or close
            mgr.requestGroupInfo(ch) { g ->
                val guest = g != null && !g.isGroupOwner && g.networkName?.endsWith("-Drift") == true && guests.isEmpty()
                if (guest || (g != null && g.isGroupOwner && g.networkName == ssid && serving.isEmpty())) {
                    Log.i(TAG, "closing a group left over from before")
                    mgr.removeGroup(ch, null)
                }
            }
        }
    }

    fun serve(ctx: Context, req: Long, reply: (Creds?, String?) -> Unit) {
        val mgr = ctx.getSystemService(WifiP2pManager::class.java) ?: return reply(null, "no Wi-Fi Direct")
        val ch = hostCh ?: mgr.initialize(ctx, Looper.getMainLooper(), null).also { hostCh = it }
        val (ssid, pass) = groupCreds(ctx)
        val t0 = System.currentTimeMillis()
        fun log(m: String) = Log.i(TAG, "%5.1fs serve %d: %s".format((System.currentTimeMillis() - t0) / 1000f, req, m))
        if (guests.isNotEmpty()) return reply(null, "on another phone's group") // one group at a time
        leaveLater?.let { main.removeCallbacks(it); leaveLater = null; guestOf = null }
        serving += req
        closeLater?.let { main.removeCallbacks(it); closeLater = null } // the warm group is wanted again

        fun answer(g: android.net.wifi.p2p.WifiP2pGroup) {
            mgr.requestDeviceInfo(ch) { me ->
                log("group ${g.networkName} on ${g.frequency} MHz, device ${me?.deviceName}")
                reply(Creds(g.networkName, g.passphrase ?: pass, me?.deviceName, g.frequency), null)
                listenUntilJoined(ctx, mgr, ch)
                invite(ctx, mgr, ch, g, ::log)
            }
        }
        fun waitForGroup(tries: Int) {
            mgr.requestGroupInfo(ch) { g ->
                when {
                    g != null && g.isGroupOwner -> {
                        starting = false
                        // given up meanwhile (the other phone can't join, so we join it instead)
                        if (req in serving) answer(g) else reply(null, "no longer needed")
                    }
                    tries < 30 -> main.postDelayed({ waitForGroup(tries + 1) }, 250)
                    else -> { starting = false; log("group never came up"); serving -= req; reply(null, "the group didn't come up") }
                }
            }
        }
        var busy = 0
        var home = homeChannel(ctx)
        fun create() {
            starting = true
            val cfg = WifiP2pConfig.Builder()
                .setNetworkName(ssid)
                .setPassphrase(pass)
                .apply { home?.let { setGroupOperatingFrequency(it) } ?: setGroupOperatingBand(WifiP2pConfig.GROUP_OWNER_BAND_5GHZ) }
                .enablePersistentMode(true)
                .build()
            mgr.createGroup(ch, cfg, object : WifiP2pManager.ActionListener {
                override fun onSuccess() { log("createGroup ok, asked for ${home ?: "5 GHz"}"); waitForGroup(0) }
                override fun onFailure(r: Int) {
                    log("createGroup failed $r")
                    // BUSY right after another group closed, or while Android is scanning: it passes
                    if (r == WifiP2pManager.BUSY && busy++ < 3) { main.postDelayed({ create() }, 700); return }
                    if (home != null) { home = null; create(); return } // that channel was refused: any 5 GHz one
                    starting = false; serving -= req; reply(null, "couldn't start a Wi-Fi Direct group ($r)") }
            })
        }
        // ours already up (another transfer)? share it; anything else in the way goes first
        mgr.requestGroupInfo(ch) { g ->
            if (g != null && g.isGroupOwner && g.networkName == ssid) { log("sharing the running group"); answer(g) }
            else if (g != null) mgr.removeGroup(ch, object : WifiP2pManager.ActionListener {
                override fun onSuccess() { create() }
                override fun onFailure(r: Int) { create() }
            })
            else create()
        }
    }

    /** Findable (listen state) only until a client is in: listening hops channels and costs speed. */
    /**
     * Invite the device that joined last (a PC that's been here before): Windows otherwise only finds us
     * once its own scan notices the phone (7–30 s). Our group is saved and that device is a member, so
     * an invitation lets it straight back in.
     */
    private fun invite(ctx: Context, mgr: WifiP2pManager, ch: WifiP2pManager.Channel, g: android.net.wifi.p2p.WifiP2pGroup, log: (String) -> Unit) {
        val addr = ctx.getSharedPreferences("drift", Context.MODE_PRIVATE).getString("p2p_last_client", null) ?: return
        if (g.clientList.any { it.deviceAddress.equals(addr, ignoreCase = true) }) return
        // An invitation needs the device in the P2P peer table, i.e. seen by a search: search, and invite
        // the moment it shows up (the PC is scanning for us at the same time, so it answers searches).
        val until = System.currentTimeMillis() + 15_000
        fun tryInvite() {
            mgr.requestPeers(ch) { peers ->
                val seen = peers?.deviceList?.any { it.deviceAddress.equals(addr, ignoreCase = true) } == true
                when {
                    seen -> {
                        val cfg = WifiP2pConfig().apply { deviceAddress = addr; wps.setup = WpsInfo.PBC }
                        mgr.connect(ch, cfg, object : WifiP2pManager.ActionListener {
                            override fun onSuccess() { log("invited $addr") }
                            override fun onFailure(r: Int) { log("invite $addr failed $r") }
                        })
                    }
                    System.currentTimeMillis() < until -> main.postDelayed({
                        mgr.requestGroupInfo(ch) { g2 -> if (g2 != null && g2.clientList.isEmpty()) tryInvite() } // stop once it joined
                    }, 300)
                    else -> log("never saw $addr to invite")
                }
            }
        }
        mgr.discoverPeers(ch, object : WifiP2pManager.ActionListener {
            override fun onSuccess() { log("searching for $addr"); tryInvite() }
            override fun onFailure(r: Int) { log("search failed $r") }
        })
    }

    private fun listenUntilJoined(ctx: Context, mgr: WifiP2pManager, ch: WifiP2pManager.Channel) {
        listenWatch?.let { main.removeCallbacks(it) }
        // (before Android 13 there's only searching, which answers searches too)
        if (Build.VERSION.SDK_INT >= 33) mgr.startListening(ch, null) else mgr.discoverPeers(ch, null)
        val started = System.currentTimeMillis()
        val w = object : Runnable {
            override fun run() {
                mgr.requestGroupInfo(ch) { g ->
                    // remember who joined, to invite them next time
                    g?.clientList?.firstOrNull()?.deviceAddress?.let {
                        ctx.getSharedPreferences("drift", Context.MODE_PRIVATE).edit().putString("p2p_last_client", it).apply()
                    }
                    if (g == null || g.clientList.isNotEmpty() || System.currentTimeMillis() - started > 60_000) {
                        stopListening(mgr, ch)
                        listenWatch = null
                    } else main.postDelayed(this, 400)
                }
            }
        }
        listenWatch = w
        main.postDelayed(w, 400)
    }

    /**
     * Start over with Wi-Fi Direct: a new saved group (new name and passphrase) and no remembered PC.
     * Apps can't delete Android's saved groups, but a new group makes every PC pair again (one prompt).
     */
    fun resetPairing(ctx: Context) {
        ctx.getSharedPreferences("drift", Context.MODE_PRIVATE).edit()
            .remove("p2p_ssid").remove("p2p_pass").remove("p2p_last_client").apply()
        val mgr = ctx.getSystemService(WifiP2pManager::class.java) ?: return
        val ch = hostCh ?: mgr.initialize(ctx, Looper.getMainLooper(), null).also { hostCh = it }
        if (serving.isEmpty() && guests.isEmpty()) mgr.removeGroup(ch, null)
        Log.i(TAG, "Wi-Fi Direct pairing reset")
    }

    private fun stopListening(mgr: WifiP2pManager, ch: WifiP2pManager.Channel) {
        if (Build.VERSION.SDK_INT >= 33) mgr.stopListening(ch, null)
        mgr.stopPeerDiscovery(ch, null)
    }

    private var closeLater: Runnable? = null

    fun unserve(ctx: Context, req: Long) {
        if (!serving.remove(req) || serving.isNotEmpty()) return
        // Keep the group a minute: a PC that just used it reconnects at once for the next share. A new
        // serve() within that minute shares the running group and cancels this.
        closeLater?.let { main.removeCallbacks(it) }
        val r = Runnable { closeLater = null; if (serving.isEmpty()) closeNow(ctx, req) }
        closeLater = r
        main.postDelayed(r, 60_000)
    }

    private fun closeNow(ctx: Context, req: Long) {
        val mgr = ctx.getSystemService(WifiP2pManager::class.java) ?: return
        val ch = hostCh ?: return
        listenWatch?.let { main.removeCallbacks(it) }; listenWatch = null
        stopListening(mgr, ch)
        mgr.removeGroup(ch, null)
        Log.i(TAG, "serve $req: group closed")
    }

    // ---------------------------------------------------------------- joining another phone's group

    /** The group we're on (or joining) as a guest, and the shares using it. Kept a minute after the last, like our own. */
    private var guestOf: String? = null
    private val guests = mutableSetOf<Long>()
    private var leaveLater: Runnable? = null

    /** Our address on a Wi-Fi Direct group, once it has given us one. */
    private fun groupAddress(iface: String?): String? = runCatching {
        java.net.NetworkInterface.getByName(iface ?: return null)?.inetAddresses?.toList()
            ?.firstOrNull { it is java.net.Inet4Address }?.hostAddress
    }.getOrNull()

    /**
     * Join a group another phone hosts, with the name and passphrase it gave us: Android goes straight in, without
     * a search and without asking on either side. [done]: the host's address and ours.
     */
    fun join(ctx: Context, req: Long, ssid: String, pass: String, frequency: Int, done: (String?, String?, String?) -> Unit) {
        val mgr = ctx.getSystemService(WifiP2pManager::class.java) ?: return done(null, null, "no Wi-Fi Direct")
        val ch = hostCh ?: mgr.initialize(ctx, Looper.getMainLooper(), null)?.also { hostCh = it } ?: return done(null, null, "no Wi-Fi Direct")
        val t0 = System.currentTimeMillis()
        fun log(m: String) = Log.i(TAG, "%5.1fs join %d: %s".format((System.currentTimeMillis() - t0) / 1000f, req, m))
        if (serving.isNotEmpty()) return done(null, null, "this phone's own group is in use") // one group at a time
        if (guests.isNotEmpty() && guestOf != ssid) return done(null, null, "on another phone's group")
        closeLater?.let { main.removeCallbacks(it); closeLater = null }
        leaveLater?.let { main.removeCallbacks(it); leaveLater = null }
        guests += req
        guestOf = ssid

        fun fail(why: String) {
            log(why)
            if (guests.remove(req) && guests.isEmpty()) { guestOf = null; mgr.cancelConnect(ch, null); mgr.removeGroup(ch, null) }
            done(null, null, why)
        }
        fun waitForGroup(until: Long) {
            if (req !in guests) return // it gave up
            mgr.requestGroupInfo(ch) { g ->
                mgr.requestConnectionInfo(ch) { info ->
                    val host = info?.takeIf { it.groupFormed && !it.isGroupOwner }?.groupOwnerAddress?.hostAddress
                    val ours = g?.takeIf { !it.isGroupOwner }?.let { groupAddress(it.`interface`) }
                    when {
                        host != null && ours != null -> {
                            log("on ${g.networkName}, ${g.frequency} MHz"); done(host, ours, null)
                        }
                        System.currentTimeMillis() > until -> fail("didn't get onto the group")
                        else -> main.postDelayed({ waitForGroup(until) }, 100)
                    }
                }
            }
        }
        var tries = 0
        fun connect() {
            if (req !in guests) return
            val cfg = WifiP2pConfig.Builder().setNetworkName(ssid).setPassphrase(pass)
                // the channel it's on saves scanning all of them
                .apply { if (frequency > 0) setGroupOperatingFrequency(frequency) }
                .enablePersistentMode(false)
                .build()
            mgr.connect(ch, cfg, object : WifiP2pManager.ActionListener {
                override fun onSuccess() { log("joining $ssid"); waitForGroup(System.currentTimeMillis() + 20_000) }
                override fun onFailure(r: Int) {
                    // BUSY right after another group closed: it passes
                    if (tries++ < 4) { log("connect failed $r"); main.postDelayed({ connect() }, 600) } else fail("couldn't join ($r)")
                }
            })
        }
        fun begin(waited: Int) { if (starting && waited < 50) main.postDelayed({ begin(waited + 1) }, 100) else mgr.requestGroupInfo(ch) { g ->
            when {
                g != null && !g.isGroupOwner && g.networkName == ssid -> { log("still on it"); waitForGroup(System.currentTimeMillis() + 2_000) }
                g != null -> mgr.removeGroup(ch, object : WifiP2pManager.ActionListener {
                    override fun onSuccess() { connect() }
                    override fun onFailure(r: Int) { connect() }
                })
                else -> connect()
            }
        } }
        begin(0)
    }

    fun leave(ctx: Context, req: Long) {
        if (!guests.remove(req) || guests.isNotEmpty()) return
        leaveLater?.let { main.removeCallbacks(it) }
        val r = Runnable { leaveLater = null; leaveNow(ctx) }
        leaveLater = r
        main.postDelayed(r, 60_000)
    }

    /** Off a group that turned out dead, so the next try joins afresh. */
    fun leaveNow(ctx: Context) {
        if (guests.isNotEmpty() || guestOf == null) return
        guestOf = null
        leaveLater?.let { main.removeCallbacks(it); leaveLater = null }
        val mgr = ctx.getSystemService(WifiP2pManager::class.java) ?: return
        val ch = hostCh ?: return
        mgr.cancelConnect(ch, null)
        mgr.requestGroupInfo(ch) { g -> if (g != null && !g.isGroupOwner) { mgr.removeGroup(ch, null); Log.i(TAG, "left ${g.networkName}") } }
    }
}
