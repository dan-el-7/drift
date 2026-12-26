using System.IO.Pipes;
using System.Text;

namespace Drift.Shell;

/// Files handed to Drift by Explorer ("Send with Drift") or the command line (`--send <path>...`).
/// Explorer starts one process per selected file; the first Drift running collects them all: the others
/// pass their paths over a pipe (same user only) and exit before any window exists.
public static class SendRequests
{
    private static readonly string Pipe = $"Drift.Send.{System.Diagnostics.Process.GetCurrentProcess().SessionId}";
    private static readonly List<string> Waiting = [];
    private static Action<List<string>>? _deliver;
    private static System.Threading.Timer? _settle;

    /// The paths after `--send`.
    public static string[] From(string[] args)
    {
        var i = Array.IndexOf(args, "--send");
        return i < 0 ? [] : args.Skip(i + 1).TakeWhile(a => !a.StartsWith("--")).ToArray();
    }

    /// Give the paths to the Drift that's already running. False if it never answered.
    public static bool Forward(string[] paths)
    {
        try
        {
            using var c = new NamedPipeClientStream(".", Pipe, PipeDirection.Out, PipeOptions.CurrentUserOnly);
            c.Connect(8000); // it may be starting up itself, with up to 100 of these in line
            c.Write(Encoding.UTF8.GetBytes(string.Join('\n', paths)));
            return true;
        }
        catch { return false; }
    }

    /// This is the running Drift: listen for the others.
    public static void Listen()
    {
        for (var n = 0; n < 4; n++)
            new Thread(() =>
            {
                while (true)
                {
                    try
                    {
                        using var s = new NamedPipeServerStream(Pipe, PipeDirection.In, NamedPipeServerStream.MaxAllowedServerInstances, PipeTransmissionMode.Byte, PipeOptions.CurrentUserOnly);
                        s.WaitForConnection();
                        using var r = new StreamReader(s, Encoding.UTF8);
                        Add(r.ReadToEnd().Split('\n', StringSplitOptions.RemoveEmptyEntries));
                    }
                    catch { Thread.Sleep(200); }
                }
            }) { IsBackground = true, Name = "drift-send-requests" }.Start();
    }

    public static void Add(string[] paths)
    {
        lock (Waiting)
        {
            Waiting.AddRange(paths.Where(p => File.Exists(p) || Directory.Exists(p)));
            Settle();
        }
    }

    /// The window is up: from now on, each batch goes here (on a pool thread).
    public static void Deliver(Action<List<string>> to)
    {
        lock (Waiting) { _deliver = to; Settle(); }
    }

    /// A selection arrives as a burst of processes: wait until it pauses.
    private static void Settle()
    {
        if (_deliver == null || Waiting.Count == 0) return;
        _settle ??= new System.Threading.Timer(_ =>
        {
            List<string> batch;
            lock (Waiting) { batch = [.. Waiting.Distinct(StringComparer.OrdinalIgnoreCase)]; Waiting.Clear(); }
            if (batch.Count > 0) _deliver?.Invoke(batch);
        });
        _settle.Change(400, Timeout.Infinite);
    }
}

/// "Send with Drift" when you right-click files or folders in Explorer. Per user, no admin needed.
/// Windows 11 lists it under "Show more options": its short menu only takes signed, packaged apps.
public static class ExplorerMenu
{
    private static readonly string[] Keys = [@"Software\Classes\*\shell\DriftSend", @"Software\Classes\Directory\shell\DriftSend"];

    /// At startup: keep the entry pointing at a Drift that exists. One that belongs to another copy that's
    /// still there is left alone, so trying a portable Drift doesn't take over the installed one's.
    public static void Refresh()
    {
        try
        {
            using var c = Microsoft.Win32.Registry.CurrentUser.OpenSubKey(Keys[0] + @"\command");
            var target = (c?.GetValue(null) as string)?.Split('"', StringSplitOptions.RemoveEmptyEntries).FirstOrDefault();
            if (target != null && File.Exists(target) && !string.Equals(target, Environment.ProcessPath, StringComparison.OrdinalIgnoreCase)) return;
        }
        catch { }
        Set(true);
    }

    public static void Set(bool on)
    {
        try
        {
            foreach (var path in Keys)
            {
                if (!on) { Microsoft.Win32.Registry.CurrentUser.DeleteSubKeyTree(path, throwOnMissingSubKey: false); continue; }
                using var k = Microsoft.Win32.Registry.CurrentUser.CreateSubKey(path);
                k.SetValue(null, "Send with Drift");
                k.SetValue("Icon", $"\"{Environment.ProcessPath}\"");
                k.SetValue("MultiSelectModel", "Player"); // up to 100 at once (the default stops at 15)
                using var c = k.CreateSubKey("command");
                c.SetValue(null, $"\"{Environment.ProcessPath}\" --send \"%1\"");
            }
        }
        catch { }
    }
}
