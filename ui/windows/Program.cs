using Microsoft.UI.Dispatching;
using Microsoft.UI.Xaml;
using Velopack;

namespace Drift;

/// Our own entry point (DISABLE_XAML_GENERATED_MAIN): Velopack gets the first look, so the
/// installer's hooks run (and exit) before any window exists, then the WinUI app starts as usual.
public static class Program
{
    /// Held while Drift runs.
    internal static System.Threading.Mutex? Single;
    internal static bool First;

    [STAThread]
    private static void Main(string[] args)
    {
        VelopackApp.Build()
            .OnBeforeUninstallFastCallback(_ => Shell.Cleanup.BeforeUninstall())
            .Run();

        // One Drift at a time (two would fight over Bluetooth). Decided here, before WinUI starts: files
        // sent from Explorer arrive as one process each, and all but one only pass theirs on.
        var paths = Shell.SendRequests.From(args);
        Single = new System.Threading.Mutex(true, $"Local\\{(args.Contains("--mock") ? "Drift.Mock" : "Drift")}.Single", out var first);
        First = first;
        if (first) { Shell.SendRequests.Listen(); Shell.SendRequests.Add(paths); }
        else if (paths.Length > 0 && Shell.SendRequests.Forward(paths)) return;

        WinRT.ComWrappersSupport.InitializeComWrappers();
        Application.Start(init =>
        {
            var context = new DispatcherQueueSynchronizationContext(DispatcherQueue.GetForCurrentThread());
            SynchronizationContext.SetSynchronizationContext(context);
            _ = new App();
        });
    }
}
