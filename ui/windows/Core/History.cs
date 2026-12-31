using System.Globalization;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Drift.Core;

/// How far one file of a share got.
public enum FileEnd
{
    /// Received here, or confirmed saved by the Drift device it went to.
    Arrived,
    /// All of it left this PC, but the other side never confirmed it (stock Quick Share can't).
    Sent,
    /// Not all of it got across.
    Missing,
}

public enum Outcome { Done, Declined, Cancelled, Failed }

public sealed record PastFile
{
    [JsonPropertyName("n")] public required string Name { get; init; }
    [JsonPropertyName("d")] public string? Folder { get; init; }
    [JsonPropertyName("s")] public required long Size { get; init; }
    [JsonPropertyName("e")] public required FileEnd End { get; init; }
}

/// One finished share, as Activity shows it.
public sealed record Past
{
    public const int KeepFiles = 500;

    /// Milliseconds since 1970.
    public required long At { get; init; }
    public required string Peer { get; init; }
    [JsonPropertyName("in")] public required bool Incoming { get; init; }
    public required string Title { get; init; }
    public required Outcome Outcome { get; init; }
    public string? Error { get; init; }
    /// How many files there were (the list is cut short for huge folders).
    public required int Count { get; init; }
    public required int Arrived { get; init; }
    public required int Missing { get; init; }
    public required long Size { get; init; }
    public required PastFile[] Files { get; init; }
    /// Received: the file (the last of several), or the folder they came in.
    public string? Saved { get; init; }
    /// `Saved` is all of it: one file, or one folder.
    public bool Whole { get; init; }

    /// What to keep of a long list: what didn't arrive goes first in line, so it's there even when a
    /// huge folder is cut short. In the order it was sent.
    public static PastFile[] Keep(IReadOnlyList<PastFile> files) =>
        files.Count <= KeepFiles ? files.ToArray()
            : Enumerable.Range(0, files.Count).OrderBy(i => files[i].End != FileEnd.Missing).Take(KeepFiles).Order().Select(i => files[i]).ToArray();

    /// In the list.
    [JsonIgnore] public string Status => Outcome switch
    {
        Outcome.Done => Incoming ? "SAVED" : "SENT",
        _ when Count > 1 && Missing < Count => $"{Count - Missing} OF {Count}",
        _ => Result.ToUpperInvariant(),
    };

    [JsonIgnore] public string Result => Outcome switch
    {
        Outcome.Done => Incoming ? "Received" : "Sent",
        Outcome.Declined => "Declined",
        Outcome.Cancelled => "Cancelled",
        _ => "Failed",
    };

    /// "3 of 5 files arrived", when not all of them did.
    [JsonIgnore] public string? Tally =>
        Outcome == Outcome.Done || Count < 2 ? null
            : Arrived + Missing == Count ? $"{Arrived} of {Count} files arrived"
            : $"{Count - Missing} of {Count} files sent{(Arrived == 0 ? ", not confirmed" : "")}";

    /// "31 Dec, 15:44", the clock as this PC writes it.
    [JsonIgnore] public string When
    {
        get
        {
            var t = DateTimeOffset.FromUnixTimeMilliseconds(Math.Clamp(At, 0, 253_402_300_799_999)).ToLocalTime();
            var day = t.ToString(t.Year == DateTimeOffset.Now.Year ? "d MMM" : "d MMM yyyy", CultureInfo.InvariantCulture);
            return $"{day}, {t.ToString("t", CultureInfo.CurrentCulture)}";
        }
    }
}

/// What was sent and received, kept across restarts (`activity.json`, the same fields as on Linux): which
/// files made it, and why the others didn't. What a text or link said is never written down.
public sealed class History
{
    private const int KeepShares = 200;

    private static readonly JsonSerializerOptions Json = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
        RespectNullableAnnotations = true, // a null name is an entry that can't be read
        Converters = { new JsonStringEnumConverter(allowIntegerValues: false) },
    };

    private readonly string? _file;
    private readonly List<Past> _shares = new();
    private readonly object _lock = new();
    private Past[]? _next;       // the newest list, not written yet
    private Task _writer = Task.CompletedTask;

    /// Newest first.
    public IReadOnlyList<Past> Shares => _shares;
    /// Goes up with every change.
    public int Version { get; private set; }

    /// dir: null keeps it in memory only (the mock core).
    public History(string? dir)
    {
        if (dir == null) return;
        _file = Path.Combine(dir, "activity.json");
        try
        {
            if (!File.Exists(_file)) return;
            foreach (var e in JsonSerializer.Deserialize<JsonElement[]>(File.ReadAllBytes(_file)) ?? [])
            {
                if (_shares.Count == KeepShares) break;
                // one entry that can't be read doesn't take the others with it
                try { if (e.Deserialize<Past>(Json) is { } p && !p.Files.Contains(null!)) _shares.Add(p); }
                catch (JsonException) { }
            }
        }
        catch { }
    }

    public void Add(Past p)
    {
        _shares.Insert(0, p);
        if (_shares.Count > KeepShares) _shares.RemoveRange(KeepShares, _shares.Count - KeepShares);
        Save();
    }

    public void Clear()
    {
        _shares.Clear();
        Save();
    }

    /// Written in order by one task at a time: a long list must not hold up the window.
    private void Save()
    {
        Version++;
        if (_file == null) return;
        lock (_lock)
        {
            var idle = _next == null;
            _next = _shares.ToArray();
            if (idle) _writer = _writer.ContinueWith(_ => Write(), TaskScheduler.Default);
        }
    }

    private void Write()
    {
        Past[]? all;
        lock (_lock) (all, _next) = (_next, null);
        if (all == null) return;
        try
        {
            Directory.CreateDirectory(Path.GetDirectoryName(_file!)!);
            // aside first, so a crash can't leave half a file
            var tmp = _file + ".tmp";
            File.WriteAllBytes(tmp, JsonSerializer.SerializeToUtf8Bytes(all, Json));
            File.Move(tmp, _file!, overwrite: true);
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) { }
    }

    /// Waits until everything is on disk (before Drift exits).
    public void Flush()
    {
        Task w;
        lock (_lock) w = _writer;
        w.Wait(TimeSpan.FromSeconds(5));
    }
}
