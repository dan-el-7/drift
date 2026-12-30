package app.drift

import android.app.DownloadManager
import android.content.ClipData
import android.content.ClipboardManager
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.provider.Settings as SysSettings
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.animation.AnimatedContent
import androidx.compose.animation.AnimatedVisibility
import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.FastOutSlowInEasing
import androidx.compose.animation.core.Spring
import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.spring
import androidx.compose.animation.core.tween
import androidx.compose.animation.fadeIn
import androidx.compose.animation.fadeOut
import androidx.compose.animation.slideInVertically
import androidx.compose.animation.slideOutVertically
import androidx.compose.animation.togetherWith
import androidx.compose.foundation.selection.toggleable
import androidx.compose.foundation.Canvas
import androidx.compose.foundation.text.BasicTextField
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.ui.graphics.SolidColor
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.platform.LocalFocusManager
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.verticalScroll
import androidx.compose.foundation.clickable
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.interaction.collectIsPressedAsState
import androidx.compose.foundation.isSystemInDarkTheme
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.gestures.detectHorizontalDragGestures
import androidx.compose.ui.graphics.asComposeRenderEffect
import androidx.compose.ui.input.pointer.pointerInput
import kotlinx.coroutines.launch
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.layout.systemBarsPadding
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.runtime.Composable
import androidx.compose.runtime.CompositionLocalProvider
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableLongStateOf
import androidx.compose.runtime.mutableFloatStateOf
import androidx.compose.ui.graphics.lerp
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.blur
import androidx.compose.ui.draw.clip
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.graphics.StrokeCap
import androidx.compose.ui.graphics.drawscope.Stroke
import androidx.compose.ui.graphics.graphicsLayer
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.text.TextStyle
import androidx.compose.ui.text.font.Font
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontVariation
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.TextUnit
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import androidx.compose.foundation.text.BasicText
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch
import kotlin.math.PI

// ------------------------------------------------------------------ tokens (design/tokens.json)

private fun geist(w: Int) = Font(R.font.geist, FontWeight(w), variationSettings = FontVariation.Settings(FontVariation.weight(w)))
private fun mono(w: Int) = Font(R.font.geist_mono, FontWeight(w), variationSettings = FontVariation.Settings(FontVariation.weight(w)))
val Geist = FontFamily(geist(400), geist(500), geist(600))
val GeistMono = FontFamily(mono(400), mono(500))

data class Palette(val bg: Color, val fg: Color, val g1: Color, val g2: Color)
private val DarkPal = Palette(Color(0xFF000000), Color(0xFFFFFFFF), Color(0xFF8A8A8A), Color(0xFF2A2A2A))
private val LightPal = Palette(Color(0xFFFFFFFF), Color(0xFF000000), Color(0xFF757575), Color(0xFFD5D5D5))
val LocalPal = staticCompositionLocalOf { DarkPal }

/** design/motion.json springs: damping ratio + response (ms) → Compose stiffness. */
private fun <T> settle() = spring<T>(dampingRatio = 1f, stiffness = stiff(420))
private fun <T> snappy() = spring<T>(dampingRatio = 0.86f, stiffness = stiff(260))
private fun <T> drop() = spring<T>(dampingRatio = 0.62f, stiffness = stiff(520))
private fun <T> puff() = spring<T>(dampingRatio = 0.72f, stiffness = stiff(640))
private fun stiff(responseMs: Int): Float { val w = 2 * PI / (responseMs / 1000.0); return (w * w).toFloat() }

@Composable
private fun T(
    text: String, size: TextUnit = 13.sp, color: Color = LocalPal.current.fg, weight: Int = 400,
    mono: Boolean = false, tracking: TextUnit = 0.sp, modifier: Modifier = Modifier, maxLines: Int = Int.MAX_VALUE, center: Boolean = false,
) = BasicText(
    text, modifier,
    style = TextStyle(color = color, fontSize = size, fontFamily = if (mono) GeistMono else Geist, fontWeight = FontWeight(weight), letterSpacing = tracking,
        textAlign = if (center) androidx.compose.ui.text.style.TextAlign.Center else androidx.compose.ui.text.style.TextAlign.Unspecified,
        lineBreak = if (center) androidx.compose.ui.text.style.LineBreak.Heading else androidx.compose.ui.text.style.LineBreak.Unspecified), // even lines
    maxLines = maxLines, overflow = TextOverflow.Ellipsis,
)

@Composable
private fun Pill(label: String, primary: Boolean = false, modifier: Modifier = Modifier, tight: Boolean = false, onClick: () -> Unit) {
    val p = LocalPal.current
    val src = remember { MutableInteractionSource() }
    val pressed by src.collectIsPressedAsState()
    val s by animateFloatAsState(if (pressed) 0.96f else 1f, snappy(), label = "press")
    Box(
        modifier
            .graphicsLayer { scaleX = s; scaleY = s }
            .clip(RoundedCornerShape(50))
            .then(if (primary) Modifier.background(p.fg) else Modifier.border(1.dp, p.g2, RoundedCornerShape(50)))
            .clickable(src, null, onClick = onClick)
            .padding(horizontal = if (tight) 8.dp else 18.dp, vertical = 11.dp),
        contentAlignment = Alignment.Center,
    ) { T(label, 14.sp, if (primary) p.bg else p.fg, 500, maxLines = 1) }
}

// ------------------------------------------------------------------ predictive back

/**
 * Predictive back for in-app screens: while the user swipes, the screen shrinks a little, leans toward
 * the edge they swipe from and fades (Android's own back preview), so they see where back goes before
 * letting go. Release runs [onBack]; cancel springs it back.
 */
private class BackPeek(val progress: Animatable<Float, *>, var edge: Int)

@Composable
private fun rememberBackPeek(enabled: Boolean, onBack: () -> Unit): BackPeek {
    val peek = remember { BackPeek(Animatable(0f), 0) }
    val scope = androidx.compose.runtime.rememberCoroutineScope()
    // each time the screen comes back, start from rest
    LaunchedEffect(enabled) { if (enabled) peek.progress.snapTo(0f) }
    androidx.activity.compose.PredictiveBackHandler(enabled) { events ->
        try {
            events.collect { e -> peek.edge = e.swipeEdge; peek.progress.snapTo(e.progress) }
            onBack()
        } catch (c: kotlin.coroutines.cancellation.CancellationException) {
            scope.launch { peek.progress.animateTo(0f, settle()) }
            throw c
        }
    }
    return peek
}

private fun Modifier.backPeek(p: BackPeek): Modifier = graphicsLayer {
    val k = p.progress.value
    if (k > 0f) {
        val s = 1f - 0.08f * k
        scaleX = s; scaleY = s
        // lean toward the swiped edge (EDGE_LEFT = 0 -> right, EDGE_RIGHT = 1 -> left)
        translationX = (if (p.edge == 0) 1 else -1) * 24.dp.toPx() * k
        alpha = 1f - 0.3f * k
        clip = true
        shape = RoundedCornerShape(28.dp * k)
    }
}

// ------------------------------------------------------------------ routes

private sealed interface Route {
    data object Home : Route
    data object Pick : Route
    data class Request(val t: Transfer) : Route
    data class Xfer(val t: Transfer) : Route
    data class Done(val t: Transfer) : Route
}

private val dismissed = mutableStateListOf<Long>()
/** Transfers sent to the background (Hide, or back): they keep running; home shows them as chips. */
private val hidden = mutableStateListOf<Long>()
private val finished = setOf(TState.Done, TState.Failed, TState.Declined, TState.Cancelled)

/** As if Hide was tapped on each: something new was shared to Drift, and that needs a device picked now. */
internal fun hideRunning() {
    hidden += Drift.transfers.filter { (it.state == TState.Waiting || it.state == TState.Xfer) && it.share !in hidden }.map { it.share }
}

private fun route(): Route {
    Drift.transfers.firstOrNull { it.state == TState.Request }?.let { return Route.Request(it) }
    Drift.transfers.firstOrNull { (it.state == TState.Waiting || it.state == TState.Xfer) && it.share !in hidden }?.let { return Route.Xfer(it) }
    if (Drift.outbox != null) return Route.Pick
    Drift.transfers.firstOrNull()?.takeIf { it.state in finished && it.share !in dismissed }?.let { return Route.Done(it) }
    return Route.Home
}

// ------------------------------------------------------------------ the app

@Composable
fun DriftUi() {
    val dark = isSystemInDarkTheme()
    val base = if (dark) DarkPal else LightPal
    var settings by remember { mutableStateOf(false) }
    var activity by remember { mutableStateOf(false) }
    var trustedOpen by remember { mutableStateOf(false) }
    val r = route()
    // back from picking a device cancels it; back from a transfer hides it (it keeps going);
    // back from a finished transfer dismisses it
    val panelPeek = rememberBackPeek(!settings && !activity && (r == Route.Pick || r is Route.Done || r is Route.Xfer)) {
        when (r) {
            Route.Pick -> { Drift.outbox = null; Drift.scan(false) }
            is Route.Xfer -> hidden += r.t.share
            is Route.Done -> dismissed += r.t.share
            else -> {}
        }
    }
    // Done: the ink floods the screen and the UI on top inverts with it (as on the desktop)
    val flood by animateFloatAsState(if (r is Route.Done && r.t.state == TState.Done) 1f else 0f, settle(), label = "flood")
    val inv = if (dark) LightPal else DarkPal
    val p = Palette(
        lerp(base.bg, inv.bg, flood), lerp(base.fg, inv.fg, flood),
        lerp(base.g1, inv.g1, flood), lerp(base.g2, inv.g2, flood),
    )
    var stageY by remember { mutableFloatStateOf(Float.NaN) }
    // status/navigation bar icons follow the ink: dark icons whenever the screen is light
    val view = androidx.compose.ui.platform.LocalView.current
    val lightBars = if (dark) flood > 0.5f else flood < 0.5f
    androidx.compose.runtime.SideEffect {
        (view.context as? android.app.Activity)?.window?.let { w ->
            androidx.core.view.WindowCompat.getInsetsController(w, view).apply {
                isAppearanceLightStatusBars = lightBars
                isAppearanceLightNavigationBars = lightBars
            }
        }
    }
    CompositionLocalProvider(LocalPal provides p) {
        Box(Modifier.fillMaxSize().background(base.bg)) {
            // the stage is the whole screen, behind everything (the puff goes edge to edge)
            Stage(r, dark, base, stageY, Modifier.fillMaxSize())
            Column(Modifier.fillMaxSize().systemBarsPadding()) {
                Row(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 14.dp), verticalAlignment = Alignment.CenterVertically) {
                    T("drift", 17.sp, weight = 600, tracking = (-0.02).em)
                    // Blitz unlocked for this transfer: a small bolt pops in beside the wordmark
                    if (r is Route.Xfer && r.t.share in Blitz.unlocked) {
                        Spacer(Modifier.width(6.dp))
                        BlitzMark(r.t.share, p.fg, Modifier.size(width = 10.dp, height = 14.dp))
                    }
                    Spacer(Modifier.weight(1f))
                    StatusLine(r)
                    IconButton("Activity", { activity = true }, Modifier.offset(x = 10.dp)) { PulseIcon(p.g1) }
                    // its circle reaches past the margin, so the gear itself lines up with it
                    IconButton("Settings", { settings = true }, Modifier.offset(x = 6.dp)) { GearIcon(p.g1) }
                }
                Spacer(Modifier.fillMaxWidth().weight(1f).onGloballyPositioned { c ->
                    stageY = c.positionInRoot().y + c.size.height / 2f
                })
                AnimatedContent(
                    targetState = r,
                    contentKey = { it::class },
                    transitionSpec = {
                        (fadeIn(tween(250)) + slideInVertically(settle()) { 40 }) togetherWith (fadeOut(tween(200)) + slideOutVertically(tween(200)) { -20 })
                    },
                    label = "panel",
                ) { Box(Modifier.backPeek(panelPeek)) { Panel(it) } }
            }
            val sheetPeek = rememberBackPeek(settings && !trustedOpen) { settings = false }
            AnimatedVisibility(settings, enter = fadeIn(tween(250)) + slideInVertically(settle()) { 60 }, exit = fadeOut(tween(200))) {
                Box(Modifier.backPeek(sheetPeek)) { SettingsSheet({ settings = false }) { trustedOpen = it } }
            }
            var openShare by remember { mutableStateOf<PastShare?>(null) }
            val activityPeek = rememberBackPeek(activity && openShare == null) { activity = false }
            AnimatedVisibility(activity, enter = fadeIn(tween(250)) + slideInVertically(settle()) { 60 }, exit = fadeOut(tween(200))) {
                Box(Modifier.backPeek(activityPeek)) { ActivitySheet({ activity = false }, openShare) { openShare = it } }
            }
            NoticeCard()
        }
    }
}

@Composable
private fun Stage(r: Route, dark: Boolean, base: Palette, cy: Float, modifier: Modifier) {
    val reduced = remember { false }
    val t = when (r) { is Route.Request -> r.t; is Route.Xfer -> r.t; is Route.Done -> r.t; else -> null }
    // as on the desktop (StageModel.Pose): the centre drop only at home and while choosing a device
    val core by animateFloatAsState(if (r == Route.Home || r == Route.Pick) 1f else 0f, settle(), label = "core")
    // as on the desktop: full ripples while idle and visible, half while picking a device
    val sonar by animateFloatAsState(if (r == Route.Home && Drift.visible) 1f else if (r == Route.Pick) 0.5f else 0f, settle(), label = "sonar")
    val peer by animateFloatAsState(if (r is Route.Request || r is Route.Xfer) 1f else 0f, drop(), label = "peer")
    val ring by animateFloatAsState(if (r is Route.Xfer && r.t.state == TState.Xfer) 1f else 0f, settle(), label = "ring")
    val prog by animateFloatAsState(t?.progress ?: 0f, settle(), label = "progress")
    val puffK by animateFloatAsState(if (r is Route.Done && r.t.state == TState.Done) 1f else 0f, puff(), label = "puff")
    val nodes = mutableListOf<Float>()
    for (d in Drift.devices) key(d.id) {
        val a = remember { Animatable(0f) }
        LaunchedEffect(r == Route.Pick) { a.animateTo(if (r == Route.Pick) 1f else 0f, drop()) }
        nodes += a.value
    }
    val m = StageModel(core, sonar, nodes, peer, ring, prog, puffK, reduced, cy, t?.bps ?: 0f, idle = r == Route.Home)
    Box(modifier) {
        when (Drift.look) {
            Look.Ink -> InkStage(m, dark, Modifier.fillMaxSize())
            Look.Monolith -> MonolithStage(m, base, Modifier.fillMaxSize())
            Look.Field -> FieldStage(m, base, Modifier.fillMaxSize())
        }
        StageLabels(r, m, t?.peer, base)
    }
}

/**
 * What the desktop puts on its stage (MainWindow: Pct, DrawPeerName, the device buttons): the
 * percentage inside the ring, the other device's name beside its drop, and each nearby device's name
 * under its drop, which is what you tap to send.
 */
@Composable
private fun StageLabels(r: Route, m: StageModel, peerName: String?, base: Palette) {
    val time by rememberTime()
    val density = LocalDensity.current
    androidx.compose.foundation.layout.BoxWithConstraints(Modifier.fillMaxSize()) {
        val cx = maxWidth / 2
        val cy = with(density) { (if (m.cy.isNaN()) constraints.maxHeight / 2f else m.cy).toDp() }
        fun Modifier.at(x: androidx.compose.ui.unit.Dp, y: androidx.compose.ui.unit.Dp) =
            offset { androidx.compose.ui.unit.IntOffset(x.roundToPx(), y.roundToPx()) }
        // Blitz: seven quick taps on the ring (no ripple, no hint: it's an easter egg)
        if (r is Route.Xfer && r.t.state == TState.Xfer) {
            val share = r.t.share
            Box(
                Modifier.at(cx - 90.dp, cy - 90.dp).size(180.dp)
                    .clickable(interactionSource = remember { MutableInteractionSource() }, indication = null) { Blitz.tap(share) },
            )
        }

        // the other device's name, right of its drop, riding Ink's bob
        if (m.peer > 0.01f && m.puff < 0.01f && !peerName.isNullOrEmpty()) {
            val bob = if (Drift.look == Look.Ink && !m.reduced) (2.2f * kotlin.math.sin(time * 1.3f + 0.4f)).dp else 0.dp
            val moving = (r as? Route.Xfer)?.t?.takeIf { it.state == TState.Xfer }
            Box(Modifier.at(cx + 22.dp, cy - StageGeo.PEER.dp - 20.dp + bob).height(40.dp).widthIn(max = maxWidth - cx - 38.dp).graphicsLayer { alpha = m.peer.coerceIn(0f, 1f) }, contentAlignment = Alignment.CenterStart) {
                Column {
                    T(peerName, 12.sp, if (moving != null) base.fg else base.g1, weight = 500, maxLines = 1)
                    // how it travels; changes while you watch (Wi-Fi, then the direct link)
                    if (moving != null) androidx.compose.animation.Crossfade(
                        if (Drift.linkDetails) linkDetail(moving.medium) else linkName(moving.medium), animationSpec = tween(250), label = "link",
                    ) { T(it, 12.sp, base.g1, maxLines = 1) }
                }
            }
        }
        // nearby devices: the label arrives once the drop has pinched off and settled; tap to send
        if (r == Route.Pick) Drift.devices.forEachIndexed { i, d ->
            val k = m.nodes.getOrNull(i) ?: return@forEachIndexed
            val o = StageGeo.node(i)
            val a = ((k - 0.8f) / 0.2f).coerceIn(0f, 1f) * k.coerceIn(0f, 1f)
            key(d.id) {
                Column(
                    Modifier.at(cx + o.x.dp - 60.dp, cy + o.y.dp - 22.dp).width(120.dp)
                        .graphicsLayer { alpha = a }
                        .clip(RoundedCornerShape(12.dp))
                        .clickable(enabled = a > 0.5f) { Drift.send(d); Drift.scan(false) }
                        // the drop is above; a long name takes a second line, downwards
                        .padding(start = 4.dp, end = 4.dp, top = 44.dp, bottom = 4.dp),
                    verticalArrangement = Arrangement.spacedBy(2.dp),
                    horizontalAlignment = Alignment.CenterHorizontally,
                ) {
                    T(d.name, 12.sp, base.fg, weight = 500, maxLines = 2, center = true)
                    // Link details adds whether it runs Drift, as on the desktop
                    val kind = d.kind + if (Drift.linkDetails && d.drift) " · drift" else ""
                    if (kind.isNotEmpty()) T(kind.uppercase(), 10.5.sp, base.g1, mono = true, tracking = 0.04.em, maxLines = 1)
                }
            }
        }
    }
}

@Composable
private fun Panel(r: Route) {
    Column(Modifier.fillMaxWidth().padding(start = 24.dp, end = 24.dp, bottom = 28.dp, top = 8.dp), verticalArrangement = Arrangement.spacedBy(6.dp)) {
        when (r) {
            Route.Home -> Home()
            Route.Pick -> Pick()
            is Route.Request -> Request(r.t)
            is Route.Xfer -> Xfer(r.t)
            is Route.Done -> Done(r.t)
        }
    }
}

@Composable
private fun Home() {
    val p = LocalPal.current
    val picker = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        if (uris.isNotEmpty()) { Drift.outbox = Outbox(uris, null); Drift.scan(true) }
    }
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(Drift.visibility) { while (true) { now = System.currentTimeMillis(); delay(1000) } }
    val folder = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { tree ->
        if (tree != null) { Drift.outbox = Outbox(emptyList(), null, listOf(tree)); Drift.scan(true) }
    }
    Running()
    T(Drift.name, 28.sp, weight = 600, tracking = (-0.03).em, maxLines = 1)
    val line = when (Drift.visibility) {
        Visibility.Hidden -> "Hidden"
        Visibility.Always -> "Visible to everyone nearby"
        Visibility.Trusted -> "Visible to trusted devices only"
        Visibility.TenMinutes -> {
            val left = ((Drift.visibleUntil - now) / 1000).coerceAtLeast(0)
            "Visible to everyone · %d:%02d".format(left / 60, left % 60)
        }
    }
    T(line, 13.sp, p.g1, mono = Drift.visibility == Visibility.TenMinutes)
    Spacer(Modifier.height(14.dp))
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        val next = when (Drift.visibility) { Visibility.TenMinutes -> Visibility.Always; Visibility.Always -> Visibility.Trusted; Visibility.Trusted -> Visibility.Hidden; Visibility.Hidden -> Visibility.TenMinutes }
        Pill(when (Drift.visibility) { Visibility.TenMinutes -> "10 min"; Visibility.Always -> "Always"; Visibility.Trusted -> "Trusted"; Visibility.Hidden -> "Hidden" }) { Drift.show(next) }
        SendPill({ picker.launch(arrayOf("*/*")) }, { folder.launch(null) })
    }
}

/**
 * Send opens the file picker at once. Its arrow (or a swipe right) offers Files and Folder, the ink way:
 * a drop buds off the end of the pill, stretches, snaps free and swells into Folder. × or a swipe left
 * runs it backwards: Folder draws in to a drop and the pill swallows it. One value drives it all, 0 (one
 * pill) to 1 (two), and a finger moves that value directly.
 */
@Composable
private fun SendPill(files: () -> Unit, folder: () -> Unit) {
    val p = LocalPal.current
    val anim = remember { Animatable(0f) }
    val scope = androidx.compose.runtime.rememberCoroutineScope()
    var open by remember { mutableStateOf(false) }
    fun go(o: Boolean) {
        open = o
        scope.launch { anim.animateTo(if (o) 1f else 0f, if (o) spring(0.66f, stiff(760)) else spring(0.95f, stiff(620))) }
    }
    androidx.activity.compose.BackHandler(open) { go(false) }

    val style = TextStyle(fontSize = 14.sp, fontFamily = Geist, fontWeight = FontWeight(500))
    val measurer = androidx.compose.ui.text.rememberTextMeasurer()
    val density = LocalDensity.current
    // in dp from here on, as plain floats
    val (sendW, filesW, folderW) = remember(density) {
        listOf("Send", "Files", "Folder").map { measurer.measure(it, style).size.width / density.density }
    }
    val k = anim.value
    val s = k.coerceIn(0f, 1f)
    fun phase(from: Float, to: Float) = ((s - from) / (to - from)).coerceIn(0f, 1f).let { it * it * (3 - 2 * it) }
    fun mix(a: Float, b: Float, t: Float) = a + (b - a) * t
    val h = 40f
    val whole = sendW + 64f          // the single pill
    val left = filesW + 36f          // Files on its own
    val right = folderW + 36f        // Folder on its own
    val away = phase(0.05f, 0.62f)   // the drop leaves the pill
    val swell = phase(0.5f, 1f)      // and becomes a button
    val leftEnd = mix(whole, left, phase(0f, 0.55f))
    val half = mix(12.5f, right / 2, swell) + (k - 1f).coerceAtLeast(0f) * 26f // the spring's overshoot, as a bulge
    val tall = mix(12.5f, h / 2, swell)
    val dropX = mix(mix(whole - 20f, left + 34f, away), left + 8f + right / 2, swell)
    val sendA = 1f - phase(0f, 0.3f)
    val filesA = phase(0.35f, 0.7f)
    val folderA = phase(0.74f, 1f)
    val total = maxOf(leftEnd, dropX + half)
    val travel = with(density) { 96.dp.toPx() }

    // Ink's recipe (blur, then keep what's over half) joins the drop to the pill. It fades to nothing at
    // both ends, where the edges are the plain shapes'.
    val goo = (minOf(s, 1f - s) * 7f).coerceIn(0f, 1f)
    // (the contrast fades with the blur: at full strength it would leave a jagged edge)
    val ink = remember(p.fg, goo) {
        val c = p.fg; val t = 1f + 11f * goo
        android.graphics.RenderEffect.createColorFilterEffect(android.graphics.ColorMatrixColorFilter(floatArrayOf(
            0f, 0f, 0f, 0f, c.red * 255, 0f, 0f, 0f, 0f, c.green * 255, 0f, 0f, 0f, 0f, c.blue * 255, 0f, 0f, 0f, t, -(t - 1) / 2 * 255,
        )))
    }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Box(
            Modifier.size(total.dp, h.dp).pointerInput(Unit) {
                detectHorizontalDragGestures(
                    onDragEnd = { go(if (open) anim.value > 0.75f else anim.value > 0.25f) },
                    onDragCancel = { go(open) },
                ) { change, dx -> change.consume(); scope.launch { anim.snapTo((anim.value + dx / travel).coerceIn(0f, 1f)) } }
            },
        ) {
            Canvas(Modifier.fillMaxSize().graphicsLayer {
                clip = false
                renderEffect = if (goo < 0.02f) null else {
                    val r = 4.6f * 1.58f * density.density * goo
                    android.graphics.RenderEffect.createChainEffect(ink, android.graphics.RenderEffect.createBlurEffect(r, r, android.graphics.Shader.TileMode.DECAL)).asComposeRenderEffect()
                }
            }) {
                fun pill(x0: Float, x1: Float, hh: Float) = drawRoundRect(
                    p.fg, Offset(x0.dp.toPx(), (h / 2 - hh).dp.toPx()), androidx.compose.ui.geometry.Size((x1 - x0).dp.toPx(), (hh * 2).dp.toPx()),
                    androidx.compose.ui.geometry.CornerRadius(hh.dp.toPx()),
                )
                pill(0f, leftEnd, h / 2)
                if (s > 0f) pill(dropX - half, dropX + half, tall)
            }
            fun Modifier.at(x: Float) = offset { androidx.compose.ui.unit.IntOffset(x.dp.roundToPx(), 0) }
            // Send and Files share a left edge, so one turns into the other in place
            if (sendA > 0f) Box(Modifier.at(18f).height(h.dp).graphicsLayer { alpha = sendA }, contentAlignment = Alignment.Center) { T("Send", 14.sp, p.bg, 500, maxLines = 1) }
            if (filesA > 0f) Box(Modifier.at(18f).height(h.dp).graphicsLayer { alpha = filesA }, contentAlignment = Alignment.Center) { T("Files", 14.sp, p.bg, 500, maxLines = 1) }
            if (folderA > 0f) Box(Modifier.at(dropX - folderW / 2).height(h.dp).graphicsLayer { alpha = folderA }, contentAlignment = Alignment.Center) { T("Folder", 14.sp, p.bg, 500, maxLines = 1, modifier = Modifier.width((folderW + 1).dp)) }
            if (sendA > 0f) Canvas(Modifier.fillMaxSize().graphicsLayer { alpha = sendA }) {
                val x = (whole - 34f).dp.toPx(); val y = size.height / 2
                drawLine(p.bg.copy(alpha = 0.25f), Offset(x, y - 8.dp.toPx()), Offset(x, y + 8.dp.toPx()), 1.dp.toPx())
                val c = (whole - 18.5f).dp.toPx(); val w = 4.dp.toPx(); val d = 2.2.dp.toPx(); val t = 1.6.dp.toPx()
                drawLine(p.bg, Offset(c - w, y - d), Offset(c, y + d), t, StrokeCap.Round)
                drawLine(p.bg, Offset(c, y + d), Offset(c + w, y - d), t, StrokeCap.Round)
            }
            // what a tap hits
            val quiet = remember { MutableInteractionSource() }
            val split = if (open) left + 4f else whole - 36f
            Box(Modifier.size(split.dp, h.dp).clickable(quiet, null, onClickLabel = "Send files") { go(false); files() })
            Box(Modifier.at(split).size((total - split).coerceAtLeast(0f).dp, h.dp)
                .clickable(quiet, null, onClickLabel = if (open) "Send a folder" else "Choose files or a folder") { if (open) { go(false); folder() } else go(true) })
        }
        val xA = phase(0.85f, 1f)
        if (xA > 0f) Box(
            Modifier.graphicsLayer { alpha = xA; scaleX = 0.5f + 0.5f * xA; scaleY = scaleX }
                .clip(RoundedCornerShape(50)).clickable(onClickLabel = "Back to Send") { go(false) }.size(36.dp, h.dp),
            contentAlignment = Alignment.Center,
        ) {
            Canvas(Modifier.size(9.dp)) {
                val w = 1.4.dp.toPx()
                drawLine(p.g1, Offset.Zero, Offset(size.width, size.height), w, StrokeCap.Round)
                drawLine(p.g1, Offset(size.width, 0f), Offset(0f, size.height), w, StrokeCap.Round)
            }
        }
    }
}

/** The desktop's Activity icon: a pulse line. */
@Composable
private fun IconButton(name: String, onClick: () -> Unit, modifier: Modifier = Modifier, icon: @Composable () -> Unit) = Box(
    modifier.size(width = 32.dp, height = 40.dp).clip(RoundedCornerShape(50))
        .clickable(role = androidx.compose.ui.semantics.Role.Button, onClickLabel = null, onClick = onClick)
        .semantics { contentDescription = name },
    contentAlignment = Alignment.Center,
) { icon() }

/** Settings: a small gear in the same line as [PulseIcon]. */
@Composable
private fun GearIcon(c: Color) = Canvas(Modifier.size(20.dp)) {
    val u = size.width / 20f
    val path = androidx.compose.ui.graphics.Path()
    var first = true
    for (i in 0 until 8) for ((r, turn) in listOf(6.2f to -0.27f, 8.3f to -0.17f, 8.3f to 0.17f, 6.2f to 0.27f)) {
        val a = i * (PI / 4).toFloat() + turn
        val x = (10f + r * kotlin.math.cos(a)) * u; val y = (10f + r * kotlin.math.sin(a)) * u
        if (first) path.moveTo(x, y) else path.lineTo(x, y)
        first = false
    }
    path.close()
    val s = Stroke(1.4.dp.toPx(), join = androidx.compose.ui.graphics.StrokeJoin.Round)
    drawPath(path, c, style = s)
    drawCircle(c, 2.6f * u, Offset(10f * u, 10f * u), style = s)
}

@Composable
private fun PulseIcon(c: Color) = Canvas(Modifier.size(width = 17.dp, height = 14.dp)) {
    val pts = listOf(0f to 0.5f, 0.25f to 0.5f, 0.42f to 0.05f, 0.58f to 0.95f, 0.75f to 0.5f, 1f to 0.5f)
    val path = androidx.compose.ui.graphics.Path()
    pts.forEachIndexed { i, (x, y) -> if (i == 0) path.moveTo(x * size.width, y * size.height) else path.lineTo(x * size.width, y * size.height) }
    drawPath(path, c, style = Stroke(1.4.dp.toPx(), cap = StrokeCap.Round, join = androidx.compose.ui.graphics.StrokeJoin.Round))
}

/** Hidden transfers that are still going, as chips (the desktop's dock); tap one to open it. */
@Composable
private fun Running() {
    val running = Drift.transfers.filter { it.share in hidden && (it.state == TState.Waiting || it.state == TState.Xfer) }
    if (running.isEmpty()) return
    Row(Modifier.padding(bottom = 10.dp), horizontalArrangement = Arrangement.spacedBy(6.dp)) {
        for (t in running.take(2)) {
            val what = if (t.state == TState.Waiting) "waiting" else "${kotlin.math.floor(t.progress * 100).toInt()}%"
            Pill("${if (t.title.length > 18) t.title.take(17) + "…" else t.title} · $what", tight = true) { hidden -= t.share }
        }
        if (running.size > 2) Pill("+${running.size - 2}", tight = true) { hidden -= running[2].share }
    }
}

@Composable
private fun Pick() {
    val p = LocalPal.current
    Drift.outbox ?: return
    Running()
    // as on the desktop: the devices are drops on the stage, named under each one; tap one to send
    T("Send ${Drift.outboxTitle()}", 22.sp, weight = 600, tracking = (-0.02).em, maxLines = 1)
    T(if (Drift.devices.isEmpty()) "Looking for nearby devices…" else "Choose a device", 13.sp, p.g1)
    // A PC's Bluetooth can stop sending while Windows, and so Drift there, still thinks it's on the air.
    // Only this side can notice.
    var long by remember { mutableStateOf(false) }
    LaunchedEffect(Drift.devices.isEmpty()) { long = false; if (Drift.devices.isEmpty()) { delay(12_000); long = true } }
    if (long) T("PC not showing up? On it, open Drift Settings and press Restart Bluetooth.", 13.sp, p.g1)
    // more files while choosing a device: they join the ones already chosen
    val more = rememberLauncherForActivityResult(ActivityResultContracts.OpenMultipleDocuments()) { uris ->
        val box = Drift.outbox
        if (uris.isNotEmpty() && box != null && box.text == null) Drift.outbox = box.copy(uris = (box.uris + uris).distinct())
    }
    Spacer(Modifier.height(10.dp))
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Pill("Cancel") { Drift.outbox = null; Drift.scan(false) }
        if (Drift.outbox?.text == null) Pill("Add files") { more.launch(arrayOf("*/*")) }
    }
}

/** The code: digits focus in one after another with a small rise, then keep floating. */
@Composable
private fun Code(pin: String) {
    val time by rememberTime()
    Row(horizontalArrangement = Arrangement.spacedBy(2.dp)) {
        pin.forEachIndexed { i, c ->
            val a = remember(pin) { Animatable(0f) }
            LaunchedEffect(pin) { delay(90L * i); a.animateTo(1f, drop()) }
            val k = a.value
            T(
                c.toString(), 56.sp, weight = 600, tracking = (-0.02).em,
                modifier = Modifier
                    .graphicsLayer {
                        alpha = k.coerceIn(0f, 1f)
                        translationY = (1 - k) * 18.dp.toPx() + kotlin.math.sin(time * 1.3f + i * 1.7f) * 1.6.dp.toPx() * k
                        rotationZ = kotlin.math.sin(time * 0.9f + i * 2.1f) * 1.2f * k
                    }
                    .blur(((1 - k).coerceIn(0f, 1f) * 10).dp),
            )
        }
    }
}

@Composable
private fun Request(t: Transfer) {
    val p = LocalPal.current
    T(if (t.drift) "${t.peer} · Drift" else t.peer, 13.sp, p.g1, maxLines = 1)
    t.pin?.let { Code(it) }
    T("wants to share ${t.phrase}", 17.sp, weight = 500, maxLines = 2)
    if (t.total > 0) T(size(t.total), 13.sp, p.g1, mono = true)
    Spacer(Modifier.height(14.dp))
    // three choices share the row evenly (a phone is too narrow for three natural-width pills)
    val three = t.drift && !t.trusted
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        val w = if (three) Modifier.weight(1f) else Modifier
        Pill("Decline", modifier = w, tight = three) { Drift.respond(t, false) }
        if (three) Pill("Always accept", modifier = Modifier.weight(1.6f), tight = true) { Drift.respond(t, true, always = true) }
        Pill("Accept", primary = true, modifier = w, tight = three) { Drift.respond(t, true) }
    }
}

@Composable
private fun Xfer(t: Transfer) {
    val p = LocalPal.current
    if (t.state == TState.Waiting) {
        T(if (t.queued) "Next to ${t.peer}" else "Waiting for ${t.peer}", 13.sp, p.g1, maxLines = 1)
        t.pin?.let { Code(it) }
        if (t.queued) {
            T(t.title, 17.sp, weight = 500, maxLines = 2)
            T("Starts once your other send to it is on its way.", 13.sp, p.g1)
        } else T("to accept ${t.phrase}", 17.sp, weight = 500, maxLines = 2)
    } else {
        T(t.title, 22.sp, weight = 600, tracking = (-0.02).em, maxLines = 1)
        T("${mb(t.done)} of ${mb(t.total)}", 13.sp, p.g1, maxLines = 1)
        XferNumbers(t)
    }
    Spacer(Modifier.height(14.dp))
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        // Hide: back to home while this keeps going (send more meanwhile, as on the desktop)
        Pill("Hide") { hidden += t.share }
        Pill("Cancel") { Drift.cancel(t) }
        if (t.share in Blitz.unlocked && t.state == TState.Xfer) {
            val ctx = LocalContext.current
            Pill("Blitz", primary = true) { Blitz.run(ctx, t) }
        }
    }
}

/** Done, speed, time left. Three equal columns, so nothing moves as the numbers change; speed sits under the ring. */
@Composable
private fun XferNumbers(t: Transfer) {
    val (bps, left) = steady(t)
    val d = LocalDensity.current
    // three numbers in a row have no room for the largest system font sizes
    CompositionLocalProvider(LocalDensity provides androidx.compose.ui.unit.Density(d.density, d.fontScale.coerceAtMost(1.15f))) {
        Row(Modifier.fillMaxWidth().padding(top = 8.dp)) {
            Stat("${kotlin.math.floor(t.progress * 100).toInt()}" to "%", "Done", Alignment.Start)
            Stat(speedOf(bps), "Speed", Alignment.CenterHorizontally)
            Stat(timeOf(left), "Left", Alignment.End)
        }
    }
}

@Composable
private fun androidx.compose.foundation.layout.RowScope.Stat(value: Pair<String, String>, label: String, side: Alignment.Horizontal) {
    val p = LocalPal.current
    Column(Modifier.weight(1f), horizontalAlignment = side) {
        Row {
            T(value.first, 28.sp, weight = 600, tracking = (-0.03).em, maxLines = 1, modifier = Modifier.alignByBaseline())
            if (value.second.isNotEmpty()) T(value.second, 13.sp, p.g1, maxLines = 1, modifier = Modifier.padding(start = 4.dp).alignByBaseline())
        }
        T(label, 13.sp, p.g1, maxLines = 1)
    }
}

/**
 * Speed and seconds left, evened out so they can be read: the raw speed jumps several times a second. Time
 * left stays unknown (null) for the first seconds, and starts over when the link changes.
 */
@Composable
private fun steady(t: Transfer): Pair<Float, Int?> {
    var shown by remember(t.share) { mutableStateOf<Pair<Float, Int?>>(0f to null) }
    LaunchedEffect(t.share) {
        var speed = 0f; var slow = 0f; var ticks = 0; var medium = t.medium
        while (true) {
            val now = t.bps.takeIf { it.isFinite() && it > 0f } ?: 0f
            if (t.medium != medium) { medium = t.medium; ticks = 0 }
            if (medium == "reconnecting") { speed = 0f; shown = 0f to null; delay(500); continue }
            if (now > 0f || ticks > 0) {
                ticks++
                // at first take what comes; then about 1 s behind for speed, 4 s for the time left
                speed += (now - speed) * maxOf(0.35f, 1f / ticks)
                slow += (now - slow) * maxOf(0.12f, 1f / ticks)
            }
            val left = if (ticks >= 6 && slow > 1000f) kotlin.math.ceil((t.total - t.done) / slow).toInt() else null
            shown = speed to left
            delay(500)
        }
    }
    return shown
}

private fun speedOf(bps: Float) = when {
    bps < 1e3f -> "–" to ""
    bps >= 1e9f -> "%.2f".format(bps / 1e9f) to "GB/s"
    bps >= 10e6f -> "%.0f".format(bps / 1e6f) to "MB/s"
    bps >= 1e5f -> "%.1f".format(bps / 1e6f) to "MB/s"
    else -> "%.0f".format(bps / 1e3f) to "KB/s"
}

private fun timeOf(s: Int?) = when {
    s == null -> "–" to ""
    s < 60 -> "$s" to "s"
    s < 3600 -> "${(s + 30) / 60}" to "min"
    else -> "%.1f".format(s / 3600f) to "h"
}

@Composable
private fun Done(t: Transfer) {
    val p = LocalPal.current
    val ctx = LocalContext.current
    val head = when (t.state) {
        TState.Done -> if (t.incoming) "Received" else "Sent"
        TState.Declined -> if (t.incoming) "Declined" else "${t.peer} declined"
        TState.Cancelled -> "Cancelled"
        else -> "Didn't go through"
    }
    T((if (t.incoming) "From " else "To ") + t.peer, 13.sp, p.g1, maxLines = 1)
    T(head, 28.sp, weight = 600, tracking = (-0.03).em)
    T(if (t.state == TState.Done && t.incoming && t.files.isNotEmpty()) "${t.title} · ${Drift.saveLabel}" else t.text ?: t.title, 13.sp, p.g1, maxLines = 3)
    if (t.state == TState.Failed || t.state == TState.Cancelled) {
        if (t.files.size > 1) T(tally(t.files.size, t.files.indices.count { t.end(it) == FileEnd.Arrived }, t.files.indices.count { t.end(it) == FileEnd.Missing }), 13.sp, p.fg, weight = 500)
        t.error?.let { T(it, 13.sp, p.g1, maxLines = 3) }
    }
    Spacer(Modifier.height(14.dp))
    Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
        Pill("Done") { dismissed += t.share }
        // a send that failed: back to choosing a device, with the same files
        val again = t.again()
        if (t.state == TState.Failed && !t.incoming && again != null)
            Pill("Try again", primary = true) { dismissed += t.share; Drift.outbox = again; Drift.scan(true) }
        if (t.state == TState.Done && t.incoming) {
            val text = t.text
            when {
                text != null && t.textKind == "url" && (text.startsWith("https://") || text.startsWith("http://")) -> {
                    Pill("Copy") { copy(ctx, text) }
                    Pill("Open", primary = true) { runCatching { ctx.startActivity(Intent(Intent.ACTION_VIEW, Uri.parse(text))) } }
                }
                text != null -> Pill("Copy", primary = true) { copy(ctx, text) }
                t.savedUris.size == 1 -> Pill("Open", primary = true) { open(ctx, t.savedUris[0]) }
                else -> Pill("Show", primary = true) { runCatching { ctx.startActivity(Intent(DownloadManager.ACTION_VIEW_DOWNLOADS).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) } }
            }
        }
    }
}

private fun copy(ctx: Context, s: String) =
    ctx.getSystemService(ClipboardManager::class.java).setPrimaryClip(ClipData.newPlainText("Drift", s))

private fun open(ctx: Context, uri: Uri) {
    val type = ctx.contentResolver.getType(uri)
    runCatching {
        ctx.startActivity(Intent(Intent.ACTION_VIEW).setDataAndType(uri, type).addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION or Intent.FLAG_ACTIVITY_NEW_TASK))
    }
}

fun size(b: Long): String = when {
    b >= 1L shl 30 -> "%.1f GB".format(b / (1L shl 30).toDouble())
    b >= 1L shl 20 -> "%.1f MB".format(b / (1L shl 20).toDouble())
    b >= 1L shl 10 -> "%.0f KB".format(b / 1024.0)
    else -> "$b B"
}

private fun rate(bps: Float) = if (bps >= 1e6f) "%.0f MB/s".format(bps / 1e6f) else "%.0f KB/s".format(bps / 1e3f)

// ------------------------------------------------------------------ settings

@Composable
private fun SettingsSheet(close: () -> Unit, onPage: (Boolean) -> Unit) {
    val p = LocalPal.current
    val ctx = LocalContext.current
    var page by remember { mutableStateOf("main") }
    LaunchedEffect(page) { onPage(page != "main") }
    val pagePeek = rememberBackPeek(page != "main") { page = "main" }
    Column(
        Modifier.fillMaxSize().background(p.bg).backPeek(pagePeek).systemBarsPadding()
            .verticalScroll(androidx.compose.foundation.rememberScrollState()).padding(start = 20.dp, end = 20.dp),
        verticalArrangement = Arrangement.spacedBy(22.dp),
    ) {
        // its own bar, matching the main one, so Close stays where Settings was
        Row(Modifier.fillMaxWidth().padding(top = 14.dp), verticalAlignment = Alignment.CenterVertically) {
            T(if (page == "main") "Settings" else "Trusted devices", 17.sp, weight = 600, tracking = (-0.02).em,
                modifier = if (page == "main") Modifier else Modifier.clip(RoundedCornerShape(8.dp)).clickable { page = "main" })
            Spacer(Modifier.weight(1f))
            T(if (page == "main") "Close" else "Back", 13.sp, p.g1,
                modifier = Modifier.clip(RoundedCornerShape(50)).clickable { if (page == "main") close() else page = "main" }.padding(8.dp))
        }
        if (page == "main") {
            NameSetting()
            // the same three choices as the desktop, side by side
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                T("Visible to", 13.sp, p.g1)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    for ((label, v) in listOf("10 min" to Visibility.TenMinutes, "Always" to Visibility.Always, "Trusted" to Visibility.Trusted, "Hidden" to Visibility.Hidden))
                        Pill(label, primary = Drift.visibility == v, modifier = Modifier.weight(1f), tight = true) { Drift.show(v) }
                }
                T(when (Drift.visibility) {
                    Visibility.TenMinutes -> "Everyone nearby, for 10 minutes, while Drift is open."
                    Visibility.Always -> "Everyone nearby, while Drift is open."
                    Visibility.Trusted -> if (Drift.trusted.isEmpty()) "Only trusted devices, and you have none yet: pick Always accept when one sends to you."
                        else "Only your trusted devices. Phones on Quick Share can't see you."
                    Visibility.Hidden -> "Nobody. You can still send."
                }, 12.sp, p.g1)
            }
            ConnectionSetting()
            val pickFolder = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocumentTree()) { uri ->
                if (uri != null) runCatching { Drift.saveInto(uri) }
            }
            Setting("Saving to", Drift.saveLabel, null, chevron = true) { pickFolder.launch(Drift.saveTree) }
            if (Drift.saveTree != null)
                T("Use Download/Drift", 13.sp, p.g1, modifier = Modifier.clip(RoundedCornerShape(50)).clickable { Drift.saveInto(null) }.padding(vertical = 4.dp))
            Column(verticalArrangement = Arrangement.spacedBy(8.dp)) {
                T("Look", 13.sp, p.g1)
                Row(horizontalArrangement = Arrangement.spacedBy(8.dp)) {
                    for (l in Look.entries) Pill(l.name, primary = Drift.look == l, modifier = Modifier.weight(1f), tight = true) { Drift.useLook(l) }
                }
            }
            Setting("Link details", if (Drift.linkDetails) "On" else "Off", "Shows how each transfer travels: Bluetooth, Wi-Fi Direct or your network.") {
                Drift.showLinkDetails(!Drift.linkDetails)
            }
            Setting("Wi-Fi Direct", "Reset pairing", "If a PC's direct link stops connecting. Your phone asks once more next time.") {
                P2p.resetPairing(ctx)
                Drift.notice = Notice("Wi-Fi Direct reset", "The next PC that connects asks you once.")
            }
            Setting("Trusted devices", if (Drift.trusted.isEmpty()) "None yet" else Drift.trusted.joinToString(", ") { it.name }, null, chevron = true) { page = "trusted" }
            val version = remember { runCatching { ctx.packageManager.getPackageInfo(ctx.packageName, 0).versionName }.getOrNull() ?: "" }
            Row(Modifier.padding(top = 6.dp, bottom = 24.dp), verticalAlignment = Alignment.CenterVertically) {
                T("Drift $version", 12.sp, p.g1, mono = true, tracking = 0.04.em)
                T("  ·  ", 12.sp, p.g2)
                T("Share log", 12.sp, p.g1, modifier = Modifier.clip(RoundedCornerShape(50)).clickable { Drift.shareLog(ctx) }.padding(vertical = 6.dp))
            }
        } else {
            if (Drift.trusted.isEmpty()) T("None yet", 17.sp, weight = 500)
            for (d in Drift.trusted) key(d.id) {
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        T(d.name, 17.sp, weight = 500, maxLines = 1)
                        T(d.id.uppercase(), 11.sp, p.g1, mono = true, tracking = 0.06.em)
                    }
                    Pill("Remove") { Drift.untrust(d.id) }
                }
            }
        }
    }
}

/** The mode in use, which unfolds in place into the three; an ink drop slides to the one you pick. */
@Composable
private fun ConnectionSetting() {
    val p = LocalPal.current
    var open by remember { mutableStateOf(false) }
    val turn by animateFloatAsState(if (open) 180f else 0f, settle(), label = "chevron")
    val at by animateFloatAsState(Drift.mode.ordinal.toFloat(), drop(), label = "drop")
    Column {
        Row(
            Modifier.fillMaxWidth().clickable(remember { MutableInteractionSource() }, null, onClickLabel = "Choose how transfers travel") { open = !open },
            verticalAlignment = Alignment.CenterVertically,
        ) {
            Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                T("Connection", 13.sp, p.g1)
                T(Drift.mode.label, 17.sp, weight = 500)
            }
            Canvas(Modifier.padding(horizontal = 2.dp).size(12.dp).graphicsLayer { rotationZ = turn }) {
                val w = 1.6.dp.toPx(); val y = size.height / 2; val d = size.width * 0.2f
                drawLine(p.g1, Offset(w, y - d), Offset(size.width / 2, y + d), w, StrokeCap.Round)
                drawLine(p.g1, Offset(size.width / 2, y + d), Offset(size.width - w, y - d), w, StrokeCap.Round)
            }
        }
        AnimatedVisibility(
            open,
            enter = fadeIn(tween(200)) + androidx.compose.animation.expandVertically(settle()),
            exit = fadeOut(tween(140)) + androidx.compose.animation.shrinkVertically(settle()),
        ) {
            val row = 56.dp
            Column(Modifier.padding(top = 12.dp)) {
                Column(Modifier.fillMaxWidth().clip(RoundedCornerShape(14.dp)).border(1.dp, p.g2, RoundedCornerShape(14.dp))) {
                    Box(Modifier.fillMaxWidth()) {
                        Column {
                            for (m in Mode.entries) Column(
                                Modifier.fillMaxWidth().height(row).clickable { Drift.useMode(m) }.padding(start = 42.dp, end = 14.dp),
                                verticalArrangement = Arrangement.spacedBy(2.dp, Alignment.CenterVertically),
                            ) {
                                T(m.label, 15.sp, weight = 500)
                                T(m.note, 12.sp, p.g1, maxLines = 1)
                            }
                        }
                        // stretches as it travels, like a drop pulled along
                        val pull = kotlin.math.abs(Drift.mode.ordinal - at).coerceAtMost(1f)
                        Canvas(Modifier.fillMaxWidth().height(row * Mode.entries.size)) {
                            val r = 5.5.dp.toPx(); val long = r * (1f + pull * 0.9f)
                            val c = Offset(21.dp.toPx(), row.toPx() * (at + 0.5f))
                            drawRoundRect(p.fg, Offset(c.x - r, c.y - long), androidx.compose.ui.geometry.Size(r * 2, long * 2), androidx.compose.ui.geometry.CornerRadius(r))
                        }
                    }
                    Box(Modifier.fillMaxWidth().height(1.dp).background(p.g2))
                    Row(
                        Modifier.fillMaxWidth().height(row).toggleable(Drift.compress, role = androidx.compose.ui.semantics.Role.Switch) { Drift.useCompression(it) }.padding(start = 42.dp, end = 16.dp),
                        verticalAlignment = Alignment.CenterVertically,
                    ) {
                        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                            T("Compression", 15.sp, weight = 500)
                            T("Shrinks files on the way", 12.sp, p.g1, maxLines = 1)
                        }
                        InkSwitch(Drift.compress)
                    }
                }
                Spacer(Modifier.height(8.dp))
                T("If the other device is set differently, the safer one is used.", 12.sp, p.g1)
            }
        }
    }
}

/** On/off (as on Windows): the drop slides across and stretches on the way. The row it sits in is what you tap. */
@Composable
private fun InkSwitch(on: Boolean) {
    val p = LocalPal.current
    val at by animateFloatAsState(if (on) 1f else 0f, drop(), label = "switch")
    val fill by androidx.compose.animation.core.animateFloatAsState(if (on) 1f else 0f, tween(200), label = "track")
    Canvas(Modifier.size(38.dp, 22.dp)) {
        drawRoundRect(androidx.compose.ui.graphics.lerp(p.g2, p.fg, fill), cornerRadius = androidx.compose.ui.geometry.CornerRadius(size.height / 2))
        val r = 7.5.dp.toPx(); val gap = size.height / 2
        val long = r * (1f + kotlin.math.abs((if (on) 1f else 0f) - at).coerceAtMost(1f) * 0.4f)
        val x = (gap + (size.width - gap * 2) * at).coerceIn(long + 2f, size.width - long - 2f)
        drawRoundRect(androidx.compose.ui.graphics.lerp(p.g1, p.bg, fill), Offset(x - long, size.height / 2 - r), androidx.compose.ui.geometry.Size(long * 2, r * 2), androidx.compose.ui.geometry.CornerRadius(r))
    }
}

/** "3 of 5 files arrived". Unconfirmed ones are called that, not counted as arrived. */
private fun tally(count: Int, arrived: Int, missing: Int): String {
    val unsure = count - arrived - missing
    return if (unsure == 0) "$arrived of $count files arrived"
    else "${count - missing} of $count files sent" + if (arrived == 0) ", not confirmed" else ""
}

private fun outcome(s: PastShare) = when (s.outcome) {
    TState.Done -> if (s.incoming) "Received" else "Sent"
    TState.Declined -> "Declined"
    TState.Cancelled -> "Cancelled"
    else -> "Failed"
}

/** Everything sent and received, newest first; tap one for its files and what went wrong. */
@Composable
private fun ActivitySheet(close: () -> Unit, open: PastShare?, show: (PastShare?) -> Unit) {
    val p = LocalPal.current
    val peek = rememberBackPeek(open != null) { show(null) }
    val ctx = LocalContext.current
    Column(Modifier.fillMaxSize().background(p.bg).backPeek(peek).systemBarsPadding().padding(horizontal = 20.dp)) {
        Row(Modifier.fillMaxWidth().padding(vertical = 14.dp), verticalAlignment = Alignment.CenterVertically) {
            T("Activity", 17.sp, weight = 600, tracking = (-0.02).em)
            Spacer(Modifier.weight(1f))
            T(if (open == null) "Close" else "Back", 13.sp, p.g1, modifier = Modifier.clip(RoundedCornerShape(50)).clickable { if (open == null) close() else show(null) }.padding(8.dp))
        }
        fun whenIt(at: Long) = android.text.format.DateUtils.formatDateTime(ctx, at,
            android.text.format.DateUtils.FORMAT_SHOW_TIME or android.text.format.DateUtils.FORMAT_SHOW_DATE or android.text.format.DateUtils.FORMAT_ABBREV_ALL)
        if (open == null) {
            if (History.shares.isEmpty()) T("Nothing yet. Things you send and receive show up here.", 13.sp, p.g1)
            androidx.compose.foundation.lazy.LazyColumn(Modifier.fillMaxSize()) {
                items(History.shares.size) { i ->
                    val s = History.shares.getOrNull(i) ?: return@items
                    Row(Modifier.fillMaxWidth().clickable { show(s) }.padding(vertical = 11.dp), verticalAlignment = Alignment.CenterVertically) {
                        Column(Modifier.weight(1f).padding(end = 12.dp), verticalArrangement = Arrangement.spacedBy(3.dp)) {
                            T(s.title, 15.sp, weight = 500, maxLines = 1)
                            T("${if (s.incoming) "From" else "To"} ${s.peer} · ${whenIt(s.at)}", 12.sp, p.g1, maxLines = 1)
                        }
                        val partly = s.outcome != TState.Done && s.count > 1 && s.missing < s.count
                        T((if (partly) "${s.count - s.missing} of ${s.count}" else outcome(s)).uppercase(), 11.sp, if (s.outcome == TState.Done) p.g1 else p.fg, mono = true, tracking = 0.06.em)
                    }
                }
                // at the end of the list, out of the way of the taps that get you here, and it asks once more
                if (History.shares.isNotEmpty()) item {
                    var sure by remember { mutableStateOf(false) }
                    LaunchedEffect(sure) { if (sure) { delay(4000); sure = false } }
                    T(if (sure) "Tap again to clear everything" else "Clear activity", 13.sp, if (sure) p.fg else p.g1,
                        modifier = Modifier.padding(top = 10.dp, bottom = 24.dp).clip(RoundedCornerShape(50)).clickable { if (sure) History.clear() else sure = true }.padding(vertical = 8.dp))
                }
            }
        } else androidx.compose.foundation.lazy.LazyColumn(Modifier.fillMaxSize()) {
            item {
                Column(Modifier.padding(bottom = 16.dp), verticalArrangement = Arrangement.spacedBy(4.dp)) {
                    T("${if (open.incoming) "From" else "To"} ${open.peer} · ${whenIt(open.at)}", 13.sp, p.g1, maxLines = 1)
                    T(outcome(open), 28.sp, weight = 600, tracking = (-0.03).em)
                    if (open.outcome != TState.Done && open.count > 1) T(tally(open.count, open.arrived, open.missing), 14.sp, weight = 500)
                    open.error?.let { T(it, 13.sp, p.g1) }
                }
            }
            if (open.files.isEmpty()) item { T(open.title, 15.sp, weight = 500, maxLines = 3) }
            items(open.files.size) { i ->
                val f = open.files[i]
                Row(Modifier.fillMaxWidth().padding(vertical = 8.dp), verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f).padding(end = 12.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                        T(f.name, 14.sp, weight = 500, maxLines = 1)
                        T(listOfNotNull(f.folder, size(f.size)).joinToString(" · "), 12.sp, p.g1, maxLines = 1)
                    }
                    T(when (f.end) {
                        FileEnd.Arrived -> if (open.incoming) "SAVED" else "ARRIVED"
                        FileEnd.Sent -> "NOT CONFIRMED"
                        FileEnd.Missing -> "DIDN'T ARRIVE"
                    }, 11.sp, if (f.end == FileEnd.Missing) p.fg else p.g1, mono = true, tracking = 0.06.em)
                }
            }
            if (open.count > open.files.size) item { T("and ${open.count - open.files.size} more", 13.sp, p.g1, modifier = Modifier.padding(vertical = 8.dp)) }
        }
    }
}

/** Edited in place, like the desktop; blank goes back to the phone's own name. */
@Composable
private fun NameSetting() {
    val p = LocalPal.current
    val focus = LocalFocusManager.current
    var text by remember { mutableStateOf(Drift.name) }
    Column(verticalArrangement = Arrangement.spacedBy(3.dp)) {
        T("Device name", 13.sp, p.g1)
        BasicTextField(
            text, { text = it.take(40) },
            singleLine = true,
            textStyle = TextStyle(color = p.fg, fontSize = 17.sp, fontFamily = Geist, fontWeight = FontWeight(500)),
            cursorBrush = SolidColor(p.fg),
            keyboardOptions = KeyboardOptions(imeAction = ImeAction.Done),
            keyboardActions = KeyboardActions(onDone = { Drift.rename(text); text = Drift.name; focus.clearFocus() }),
            modifier = Modifier.fillMaxWidth(),
        )
        T("Phones and PCs see “${Drift.name}”.", 12.sp, p.g1)
    }
}

/** Top right, as on the desktop: visibility, or the code while waiting. While moving it's empty: the link is by the device. */
@Composable
private fun StatusLine(r: Route) {
    val p = LocalPal.current
    var now by remember { mutableLongStateOf(System.currentTimeMillis()) }
    LaunchedEffect(Unit) { while (true) { now = System.currentTimeMillis(); delay(1000) } }
    // the code while waiting, link details after, visibility otherwise
    val t = when (r) { is Route.Xfer -> r.t; is Route.Request -> r.t; is Route.Done -> r.t; else -> null }
    val text = when {
        t != null && t.state == TState.Xfer -> ""
        t != null && t.state in setOf(TState.Waiting, TState.Request) && t.pin != null -> "code ${t.pin}"
        t != null && t.state in setOf(TState.Waiting, TState.Request) -> "waiting"
        r is Route.Done && t != null && t.state == TState.Done && Drift.linkDetails && (t.medium ?: "bluetooth") != "bluetooth" -> linkDetail(t.medium)
        r is Route.Done -> ""
        r == Route.Pick -> "looking"
        Drift.visibility == Visibility.Hidden -> "hidden"
        Drift.visibility == Visibility.Always -> "visible"
        Drift.visibility == Visibility.Trusted -> "trusted only"
        else -> {
            val left = ((Drift.visibleUntil - now) / 1000).coerceAtLeast(0)
            "visible %d:%02d".format(left / 60, left % 60)
        }
    }
    T(text.uppercase(), 11.sp, p.g1, mono = true, tracking = 0.08.em, maxLines = 1,
        // as far from the activity icon as that is from the gear (the icons sit inside wider buttons)
        modifier = Modifier.offset(x = 8.5.dp))
}

/** The link in plain words (MainWindow.LinkName). */
private fun linkName(medium: String?) = when (medium ?: "bluetooth") {
    "reconnecting" -> "Reconnecting"
    "bluetooth" -> "Bluetooth"
    "lan" -> "Wi-Fi"
    "hotspot", "direct", "phone_hosted" -> "Direct link"
    "same_hotspot" -> "Hotspot"
    "dual" -> "Direct + Wi-Fi"
    else -> medium!!
}

/** The precise link, for Link details (MainWindow.LinkDetail). On the phone, "direct" is our own group. */
private fun linkDetail(medium: String?) = when (medium ?: "bluetooth") {
    "reconnecting" -> "Reconnecting"
    "bluetooth" -> "Bluetooth"
    "lan" -> "Wi-Fi LAN"
    "hotspot" -> "Hotspot"
    "direct" -> "Wi-Fi Direct"
    "phone_hosted" -> "Phone's Wi-Fi Direct"
    "same_hotspot" -> "Your hotspot"
    "dual" -> "Wi-Fi Direct + Wi-Fi"
    else -> medium!!
}

/** MainWindow.Mb: GB with two decimals, whole MB from 10 up, one decimal below. */
private fun mb(b: Long) = when {
    b >= 1_000_000_000 -> "%.2f GB".format(b / 1e9)
    b >= 10_000_000 -> "%.0f MB".format(b / 1e6)
    else -> "%.1f MB".format(maxOf(0.1, b / 1e6))
}

@Composable
private fun Setting(label: String, value: String, note: String?, chevron: Boolean = false, onClick: (() -> Unit)?) {
    val p = LocalPal.current
    // the chevron is centred on the label + value block, not on the value line
    Row(
        // no rounded clip: its corner shaved the first letter of a note's last line ("once" -> "nce")
        Modifier.fillMaxWidth().then(if (onClick != null) Modifier.clickable(onClick = onClick) else Modifier),
        verticalAlignment = Alignment.CenterVertically,
    ) {
        Column(Modifier.weight(1f), verticalArrangement = Arrangement.spacedBy(3.dp)) {
            T(label, 13.sp, p.g1)
            T(value, 17.sp, weight = 500, maxLines = 1)
            note?.let { T(it, 12.sp, p.g1) }
        }
        if (chevron) T("›", 22.sp, p.g1)
    }
}

// ------------------------------------------------------------------ the notice card

/** Every pop-up is this card: an "i" whose ring draws on, the stem follows, the dot drops in. */
@Composable
private fun NoticeCard() {
    val p = LocalPal.current
    val n = Drift.notice
    AnimatedVisibility(n != null, enter = fadeIn(tween(250)) + slideInVertically(settle()) { -30 }, exit = fadeOut(tween(200))) {
        val shown = remember { mutableStateOf(n) }
        if (n != null) shown.value = n
        val cur = shown.value ?: return@AnimatedVisibility
        LaunchedEffect(cur) { if (!cur.lasting) { delay(5000); if (Drift.notice == cur) Drift.notice = null } }
        Row(
            Modifier.padding(top = 56.dp, start = 16.dp, end = 16.dp).fillMaxWidth()
                .clip(RoundedCornerShape(14.dp)).background(p.bg).border(1.dp, p.g2, RoundedCornerShape(14.dp))
                // the card sits over the top bar: a tap that misses × must not open Settings behind it
                .clickable(remember { MutableInteractionSource() }, null) {}
                .padding(start = 14.dp, top = 14.dp, bottom = 14.dp),
            verticalAlignment = Alignment.Top,
        ) {
            InfoMark(p.fg)
            Column(Modifier.weight(1f).padding(start = 12.dp, end = 8.dp), verticalArrangement = Arrangement.spacedBy(2.dp)) {
                T(cur.title, 14.sp, weight = 500)
                cur.detail?.let { T(it, 12.5.sp, p.g1) }
                cur.action?.let { (label, run) -> Spacer(Modifier.height(6.dp)); Pill(label, primary = true, tight = true) { run() } }
            }
            // a finger-sized target, reaching into the card's corner
            Box(
                Modifier.offset(y = (-14).dp).size(48.dp).clip(RoundedCornerShape(50)).clickable(onClickLabel = "Dismiss") { Drift.notice = null },
                contentAlignment = Alignment.Center,
            ) { T("×", 20.sp, p.g1) }
        }
    }
}

@Composable
private fun InfoMark(c: Color) {
    val ring = remember { Animatable(0f) }
    val stem = remember { Animatable(0f) }
    val dot = remember { Animatable(0f) }
    val time by rememberTime()
    LaunchedEffect(Unit) {
        ring.animateTo(1f, tween(520, easing = FastOutSlowInEasing))
        stem.animateTo(1f, tween(260, easing = FastOutSlowInEasing))
        dot.animateTo(1f, drop())
    }
    Canvas(Modifier.size(20.dp)) {
        val w = 1.5.dp.toPx()
        val r = size.minDimension / 2 - w
        drawArc(c, -90f, 360f * ring.value, false, topLeft = Offset(w, w), size = androidx.compose.ui.geometry.Size(r * 2, r * 2), style = Stroke(w, cap = StrokeCap.Round))
        val cx = size.width / 2
        val top = size.height * 0.45f
        val bottom = size.height * 0.72f
        if (stem.value > 0f) drawLine(c, Offset(cx, top), Offset(cx, top + (bottom - top) * stem.value), w, StrokeCap.Round)
        val breath = 1f + 0.12f * kotlin.math.sin(time * 2.2f) * dot.value
        if (dot.value > 0f) drawCircle(c, 1.2.dp.toPx() * dot.value * breath, Offset(cx, size.height * 0.30f - (1 - dot.value) * 6.dp.toPx()))
    }
}
