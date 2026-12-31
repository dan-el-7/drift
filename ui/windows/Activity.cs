using Drift.Core;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Shapes;
using D = Drift.Design.Design;

namespace Drift;

/// Activity: what's running, then what's finished (that list outlives a restart), and a page for each
/// finished share.
public sealed partial class MainWindow
{
    private readonly History _history;
    /// The finished share whose page is open, over the list.
    private Past? _past;
    private readonly Dictionary<Transfer, TextBlock> _activityStatus = new();

    private void Remember(Transfer t, string? why)
    {
        var ends = Enumerable.Range(0, t.Files.Length).Select(t.End).ToArray();
        _history.Add(new Past
        {
            At = DateTimeOffset.UtcNow.ToUnixTimeMilliseconds(),
            Peer = t.Peer,
            Incoming = t.Incoming,
            Title = t.Title,
            Outcome = t.State switch { TState.Done => Outcome.Done, TState.Declined => Outcome.Declined, TState.Cancelled => Outcome.Cancelled, _ => Outcome.Failed },
            Error = why?.Split(". Try again")[0], // "Try again: ..." is advice for right then
            Count = ends.Length,
            Arrived = ends.Count(e => e == FileEnd.Arrived),
            Missing = ends.Count(e => e == FileEnd.Missing),
            Size = t.Size,
            Files = Past.Keep(t.Files.Select((f, i) => new PastFile { Name = f.Name, Folder = f.Folder, Size = f.Size, End = ends[i] }).ToArray()),
            Saved = t.Incoming ? t.SavedPath : null,
            Whole = t.Files.Length == 1 || t.Folder != null,
        });
    }

    /// Drift is closing: what was still going ends here, and the core no longer says so.
    private void RememberRunning()
    {
        foreach (var t in Enumerable.Reverse(_transfers).Where(t => t.Active))
        {
            t.State = TState.Cancelled;
            Remember(t, "Drift was closed");
        }
        _history.Flush();
    }

    private void RenderActivity()
    {
        var running = _transfers.Where(t => t.Active).ToList();
        // the sheet's name leads the signature: an empty Activity must never look "unchanged"
        // (it used to leave Settings on screen when nothing had been transferred yet)
        var sig = $"activity {_history.Version}|" + string.Join("|", running.Select(t => $"{t.GetHashCode()}:{t.State}"));
        if (sig == _sheetSig)
        {
            foreach (var (t, tb) in _activityStatus) tb.Text = Status(t);
            return;
        }
        _sheetSig = sig;
        _activityStatus.Clear();
        SheetBody.Children.Clear();
        if (running.Count == 0 && _history.Shares.Count == 0)
        {
            SheetBody.Children.Add(Words("Nothing yet. Things you send and receive show up here.", 13, D.Grey1, new Thickness(8, 20, 8, 0)));
            return;
        }
        foreach (var t in running)
        {
            var status = StatusText(Status(t), false);
            _activityStatus[t] = status;
            var row = Row(NotDoneIcon(), t.Title, $"{(t.Incoming ? "From" : "To")} {t.Peer} · {Mb(t.Size)}", status);
            row.Click += (_, _) => Go(t.State switch { TState.Request => Route.Request, TState.Xfer => Route.Transfer, _ => Route.Waiting }, t);
            SheetBody.Children.Add(row);
        }
        foreach (var p in _history.Shares)
        {
            var row = Row(p.Outcome == Outcome.Done ? DoneIcon() : NotDoneIcon(), p.Title, $"{(p.Incoming ? "From" : "To")} {p.Peer} · {p.When}", StatusText(p.Status, p.Outcome != Outcome.Done));
            row.Click += (_, _) => OpenPast(p);
            SheetBody.Children.Add(row);
        }
        if (_history.Shares.Count > 0) SheetBody.Children.Add(ClearButton());
    }

    /// The second click clears; the first one is forgotten after 4 seconds.
    private Button ClearButton()
    {
        var b = new Button
        {
            Style = Bare, FontSize = 13, Padding = new Thickness(8, 6, 10, 6), Margin = new Thickness(0, 10, 0, 16), CornerRadius = new CornerRadius(12),
            FontFamily = (FontFamily)Application.Current.Resources["DriftText"],
        };
        void Say(bool sure)
        {
            b.Content = sure ? "Click again to clear everything" : "Clear activity";
            b.Foreground = Brush(sure ? D.Fg : D.Grey1);
        }
        Say(false);
        var sure = false;
        b.Click += (_, _) =>
        {
            if (sure)
            {
                _history.Clear();
                RenderSheet();
                RenderFooter(false);
                return;
            }
            Say(sure = true);
            Once(4000, () => Say(sure = false));
        };
        return b;
    }

    // The page has a scroller of its own, so the list behind it stays where it was.
    private void OpenPast(Past p)
    {
        _past = p;
        RenderPast(p);
        PastPage.ChangeView(null, 0, null, disableAnimation: true);
        ShowPast(true);
    }

    private void ShowPast(bool on)
    {
        if (!on) _past = null;
        PastPage.Visibility = on ? Visibility.Visible : Visibility.Collapsed;
        SheetList.Visibility = on ? Visibility.Collapsed : Visibility.Visible;
        FadeSheet();
    }

    private void RenderPast(Past p)
    {
        PastBody.Children.Clear();
        var back = new Button
        {
            Style = Bare, Content = "\u2039  Activity", FontSize = 13, Padding = new Thickness(8, 6, 10, 6), CornerRadius = new CornerRadius(12),
            Foreground = Brush(D.Fg), FontFamily = (FontFamily)Application.Current.Resources["DriftText"], Margin = new Thickness(0, 0, 0, 8),
        };
        Microsoft.UI.Xaml.Automation.AutomationProperties.SetName(back, "Back to Activity");
        back.Click += (_, _) => ShowPast(false);
        PastBody.Children.Add(back);

        var head = new StackPanel { Spacing = 3, Margin = new Thickness(9, 0, 8, 14) };
        head.Children.Add(Words($"{(p.Incoming ? "From" : "To")} {p.Peer} · {p.When}", 13, D.Grey1));
        head.Children.Add(new TextBlock { Text = p.Result, FontFamily = (FontFamily)Application.Current.Resources["DriftDisplay"], FontSize = 21, FontWeight = Microsoft.UI.Text.FontWeights.Medium, CharacterSpacing = -35, Foreground = Brush(D.Fg) });
        if (p.Tally is { } tally) head.Children.Add(Words(tally, 13, D.Fg));
        if (p.Error is { } why) head.Children.Add(Words(why, 13, D.Grey1));
        if (p.Saved is { } path)
        {
            var folder = Directory.Exists(path);
            if (folder || File.Exists(path))
            {
                var pills = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 8, Margin = new Thickness(0, 10, 0, 0) };
                if (p.Whole) pills.Children.Add(Pill(folder ? "Open folder" : "Open", true, () => Launch(path)));
                if (!folder) pills.Children.Add(Pill("Show in folder", false, () => Launch("explorer.exe", $"/select,\"{path}\"")));
                head.Children.Add(pills);
            }
            else head.Children.Add(Words("It has been moved or deleted since.", 13, D.Grey1));
        }
        PastBody.Children.Add(head);

        if (p.Files.Length == 0) PastBody.Children.Add(FileLine(p.Title, null, "", false));
        foreach (var f in p.Files)
            PastBody.Children.Add(FileLine(f.Name, f.Folder is { Length: > 0 } d ? $"{d} · {Mb(f.Size)}" : Mb(f.Size), f.End switch
            {
                FileEnd.Arrived => p.Incoming ? "SAVED" : "ARRIVED",
                FileEnd.Sent => "NOT CONFIRMED",
                _ => "DIDN'T ARRIVE",
            }, f.End == FileEnd.Missing));
        if (p.Count > p.Files.Length) PastBody.Children.Add(Words($"and {p.Count - p.Files.Length} more", 13, D.Grey1, new Thickness(8, 10, 8, 16)));
    }

    private static Grid FileLine(string name, string? sub, string status, bool missing)
    {
        var g = new Grid { ColumnSpacing = 12, Padding = new Thickness(8, 11, 8, 11), BorderThickness = new Thickness(0, 0, 0, 1), BorderBrush = Brush(D.Grey2) };
        g.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        g.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        g.Children.Add(TwoLines(name, sub));
        var s = StatusText(status, missing);
        Grid.SetColumn(s, 1);
        g.Children.Add(s);
        return g;
    }

    private static StackPanel TwoLines(string title, string? sub)
    {
        var font = (FontFamily)Application.Current.Resources["DriftText"];
        var texts = new StackPanel { Spacing = 1 };
        texts.Children.Add(new TextBlock { Text = title, FontSize = 13, FontWeight = Microsoft.UI.Text.FontWeights.Medium, Foreground = Brush(D.Fg), TextTrimming = TextTrimming.CharacterEllipsis, FontFamily = font });
        if (sub != null) texts.Children.Add(new TextBlock { Text = sub, FontSize = 11.5, Foreground = Brush(D.Grey1), TextTrimming = TextTrimming.CharacterEllipsis, FontFamily = font });
        return texts;
    }

    private static TextBlock Words(string text, double size, Windows.UI.Color color, Thickness margin = default) => new()
    {
        Text = text, FontSize = size, Foreground = Brush(color), Margin = margin, TextWrapping = TextWrapping.Wrap,
        FontFamily = (FontFamily)Application.Current.Resources["DriftText"],
    };

    private static TextBlock StatusText(string text, bool strong) => new()
    {
        Text = text, FontFamily = (FontFamily)Application.Current.Resources["DriftMono"], FontSize = 10.5, CharacterSpacing = 40,
        Foreground = Brush(strong ? D.Fg : D.Grey1), VerticalAlignment = VerticalAlignment.Center,
    };

    private static Ellipse NotDoneIcon() => new() { Width = 13, Height = 13, Stroke = Brush(D.Grey1), StrokeThickness = 1 };
}
