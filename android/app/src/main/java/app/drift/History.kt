package app.drift

import android.content.Context
import androidx.compose.runtime.mutableStateListOf
import org.json.JSONArray
import org.json.JSONObject
import java.io.File

/** How far one file of a share got. */
enum class FileEnd {
    /** Received here, or confirmed saved by the Drift device it went to. */
    Arrived,
    /** All of it left this phone, but the other side never confirmed it (stock Quick Share can't). */
    Sent,
    /** Not all of it got across. */
    Missing,
}

class PastFile(val name: String, val folder: String?, val size: Long, val end: FileEnd)

/** One finished share, as Activity shows it. */
class PastShare(
    val at: Long,
    val peer: String,
    val incoming: Boolean,
    val title: String,
    val outcome: TState,
    val error: String?,
    val files: List<PastFile>,
    /** How many files there were (the list is cut short for huge folders). */
    val count: Int,
    val arrived: Int,
    val missing: Int,
    val size: Long,
)

/** What was sent and received, kept across restarts: which files made it, and why the others didn't. */
object History {
    private const val KEEP = 200
    private const val KEEP_FILES = 500
    val shares = mutableStateListOf<PastShare>()
    private val disk = java.util.concurrent.Executors.newSingleThreadExecutor()
    private lateinit var file: File

    fun load(ctx: Context) {
        file = File(ctx.filesDir, "activity.json")
        shares.clear()
        runCatching {
            val a = JSONArray(file.readText())
            for (i in 0 until a.length()) runCatching { shares += read(a.getJSONObject(i)) }
        }
    }

    fun add(t: Transfer) {
        val ends = t.files.indices.map { t.end(it) }
        // what didn't arrive leads the list, so it's there even when a huge folder is cut short
        val order = t.files.indices.sortedBy { if (ends[it] == FileEnd.Missing) 0 else 1 }.take(KEEP_FILES).sorted()
        shares.add(0, PastShare(
            System.currentTimeMillis(), t.peer, t.incoming, t.title, t.state, t.error,
            order.map { i -> t.files[i].let { PastFile(it.name, it.folder, it.size, ends[i]) } },
            t.files.size, ends.count { it == FileEnd.Arrived }, ends.count { it == FileEnd.Missing }, t.total,
        ))
        while (shares.size > KEEP) shares.removeAt(shares.lastIndex)
        save()
    }

    fun clear() {
        shares.clear()
        save()
    }

    private fun save() {
        val all = shares.toList()
        disk.execute {
            runCatching {
                val a = JSONArray()
                all.forEach { a.put(write(it)) }
                // written beside and swapped in: a crash mid-write can't lose the list
                val tmp = File(file.parentFile, "activity.tmp")
                tmp.writeText(a.toString())
                tmp.renameTo(file)
            }
        }
    }

    private fun write(s: PastShare) = JSONObject()
        .put("at", s.at).put("peer", s.peer).put("in", s.incoming).put("title", s.title).put("outcome", s.outcome.name)
        .put("error", s.error).put("count", s.count).put("arrived", s.arrived).put("missing", s.missing).put("size", s.size)
        .put("files", JSONArray().also { a ->
            s.files.forEach { a.put(JSONObject().put("n", it.name).put("d", it.folder).put("s", it.size).put("e", it.end.name)) }
        })

    private fun read(o: JSONObject): PastShare {
        val f = o.getJSONArray("files")
        return PastShare(
            o.getLong("at"), o.getString("peer"), o.getBoolean("in"), o.getString("title"), TState.valueOf(o.getString("outcome")),
            o.optString("error").ifEmpty { null },
            (0 until f.length()).map { i ->
                f.getJSONObject(i).let { PastFile(it.getString("n"), it.optString("d").ifEmpty { null }, it.getLong("s"), FileEnd.valueOf(it.getString("e"))) }
            },
            o.getInt("count"), o.getInt("arrived"), o.getInt("missing"), o.getLong("size"),
        )
    }
}
