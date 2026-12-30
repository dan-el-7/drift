using System.Globalization;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Documents;
using Microsoft.UI.Xaml.Media;
using D = Drift.Design.Design;

namespace Drift;

/// Done, speed, time left (as on the phone, Ui.kt XferNumbers). Three equal columns, so nothing moves as the
/// numbers change; speed sits under the ring.
public sealed class XferNumbers : Grid
{
    private readonly (Run value, Run unit)[] _cells;

    public XferNumbers()
    {
        Margin = new Thickness(0, 7, 0, 0);
        _cells = new[] { "Done", "Speed", "Left" }.Select((label, i) =>
        {
            ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
            var side = i switch { 0 => HorizontalAlignment.Left, 1 => HorizontalAlignment.Center, _ => HorizontalAlignment.Right };
            var font = (FontFamily)Application.Current.Resources["DriftText"];
            var value = new Run { FontSize = 24, FontWeight = Microsoft.UI.Text.FontWeights.SemiBold, CharacterSpacing = -30, FontFamily = (FontFamily)Application.Current.Resources["DriftDisplay"], Foreground = new SolidColorBrush(D.Fg) };
            var unit = new Run { FontSize = 12, Foreground = new SolidColorBrush(D.Grey1) };
            var number = new TextBlock { FontFamily = font, HorizontalAlignment = side, LineHeight = 28, LineStackingStrategy = LineStackingStrategy.BlockLineHeight };
            number.Inlines.Add(value);
            number.Inlines.Add(unit);
            var cell = new StackPanel();
            cell.Children.Add(number);
            cell.Children.Add(new TextBlock { Text = label, FontFamily = font, FontSize = 12, Foreground = new SolidColorBrush(D.Grey1), HorizontalAlignment = side });
            SetColumn(cell, i);
            Children.Add(cell);
            return (value, unit);
        }).ToArray();
    }

    public void Show(double progress, Steady s)
    {
        Set(0, ($"{Math.Floor(progress * 100)}", "%"));
        Set(1, Speed(s.Bps));
        Set(2, Time(s.Left));
    }

    private void Set(int i, (string value, string unit) v)
    {
        var unit = v.unit.Length > 0 ? "\u2005" + v.unit : ""; // a narrow space
        if (_cells[i].value.Text != v.value) _cells[i].value.Text = v.value;
        if (_cells[i].unit.Text != unit) _cells[i].unit.Text = unit;
    }

    private static string N(double v, string f) => v.ToString(f, CultureInfo.CurrentCulture);

    internal static (string, string) Speed(double bps) => bps switch
    {
        < 1e3 => ("\u2013", ""),
        >= 1e9 => (N(bps / 1e9, "0.00"), "GB/s"),
        >= 10e6 => (N(bps / 1e6, "0"), "MB/s"),
        >= 1e5 => (N(bps / 1e6, "0.0"), "MB/s"),
        _ => (N(bps / 1e3, "0"), "KB/s"),
    };

    internal static (string, string) Time(int? s) => s switch
    {
        null => ("\u2013", ""),
        < 60 => ($"{s}", "s"),
        < 3600 => ($"{(s + 30) / 60}", "min"),
        _ => (N(s.Value / 3600.0, "0.0"), "h"),
    };
}

/// Speed and seconds left, evened out so they can be read (the raw speed jumps several times a second). Time
/// left stays unknown for the first seconds, and starts over when the link changes. Call it twice a second.
public sealed class Steady
{
    public double Bps { get; private set; }
    public int? Left { get; private set; }
    private double _slow;
    private int _ticks;
    private string? _medium;

    public void Tick(double bps, long left, string medium)
    {
        if (!double.IsFinite(bps) || bps < 0) bps = 0;
        if (medium != _medium) (_medium, _ticks) = (medium, 0);
        if (medium == "reconnecting") { (Bps, Left) = (0, null); return; }
        if (bps > 0 || _ticks > 0)
        {
            _ticks++;
            // at first take what comes; then about 1 s behind for speed, 4 s for the time left
            Bps += (bps - Bps) * Math.Max(0.35, 1.0 / _ticks);
            _slow += (bps - _slow) * Math.Max(0.12, 1.0 / _ticks);
        }
        Left = _ticks >= 6 && _slow > 1000 ? (int)Math.Min(int.MaxValue, Math.Ceiling(left / _slow)) : null;
    }
}
