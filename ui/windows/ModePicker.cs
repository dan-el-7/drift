using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Media;
using Microsoft.UI.Xaml.Media.Animation;
using D = Drift.Design.Design;
using Path = Microsoft.UI.Xaml.Shapes.Path;

namespace Drift;

/// Settings > Connection (as on the phone, Ui.kt ConnectionSetting): the mode in use with a chevron; it
/// unfolds in place into the three modes, and an ink drop slides to the one you pick. Compression sits below them.
public sealed class ModePicker : StackPanel
{
    public static readonly (string Id, string Name, string Note)[] Modes =
    [
        ("direct", "Direct", "Device to device"),
        ("dual", "Dual", "Direct and Wi-Fi at once"),
        ("wifi", "Wi-Fi only", "Through your router"),
    ];
    private const double RowH = 52;

    private readonly TextBlock _value = Text("", 13, D.Fg, medium: true);
    private readonly RotateTransform _turn = new() { CenterX = 4, CenterY = 2 };
    private readonly Border _card;
    private readonly TranslateTransform _drop = new();
    private readonly Button[] _rows;
    private readonly Button _head;
    private readonly Control _zip;
    private bool _open;

    public ModePicker(string mode, Action<string> pick, Control compression)
    {
        Spacing = 8;
        var head = new StackPanel { Orientation = Orientation.Horizontal, Spacing = 10 };
        head.Children.Add(_value);
        head.Children.Add(new Path
        {
            Data = (Geometry)Microsoft.UI.Xaml.Markup.XamlBindingHelper.ConvertValue(typeof(Geometry), "M0,0 L4,4 L8,0"),
            Stroke = Ink(D.Fg), StrokeThickness = 1.5, StrokeStartLineCap = PenLineCap.Round, StrokeEndLineCap = PenLineCap.Round, StrokeLineJoin = PenLineJoin.Round,
            VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 2, 0, 0), RenderTransform = _turn,
        });
        _head = new Button { Style = (Style)Application.Current.Resources["Pill"], Content = head, HorizontalAlignment = HorizontalAlignment.Left };
        _head.Click += (_, _) => Toggle(!_open);
        Children.Add(_head);

        var rows = new StackPanel();
        var body = new Grid { Height = RowH * Modes.Length };
        _rows = Modes.Select((m, i) =>
        {
            var words = new StackPanel { Spacing = 2, VerticalAlignment = VerticalAlignment.Center };
            words.Children.Add(Text(m.Name, 13, D.Fg, medium: true));
            words.Children.Add(Text(m.Note, 11.5, D.Grey1));
            var b = new Button
            {
                Style = (Style)Application.Current.Resources["Bare"], Content = words, Height = RowH, Padding = new Thickness(38, 0, 14, 0),
                HorizontalAlignment = HorizontalAlignment.Stretch, HorizontalContentAlignment = HorizontalAlignment.Stretch, CornerRadius = new CornerRadius(13),
            };
            AutomationProperties.SetName(b, $"{m.Name}. {m.Note}");
            b.Click += (_, _) => { Select(i, animate: true); pick(m.Id); };
            rows.Children.Add(b);
            return b;
        }).ToArray();
        body.Children.Add(rows);
        body.Children.Add(new Microsoft.UI.Xaml.Shapes.Ellipse
        {
            Width = 10, Height = 10, Fill = Ink(D.Fg), HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Top,
            Margin = new Thickness(15, (RowH - 10) / 2, 0, 0), RenderTransform = _drop, IsHitTestVisible = false,
        });
        var zip = new Grid { Height = RowH, Padding = new Thickness(38, 0, 14, 0) };
        var about = new StackPanel { Spacing = 2, VerticalAlignment = VerticalAlignment.Center };
        about.Children.Add(Text("Compression", 13, D.Fg, medium: true));
        about.Children.Add(Text("Shrinks files on the way", 11.5, D.Grey1));
        zip.Children.Add(about);
        _zip = compression;
        _zip.HorizontalAlignment = HorizontalAlignment.Right;
        _zip.VerticalAlignment = VerticalAlignment.Center;
        zip.Children.Add(_zip);
        var all = new StackPanel();
        all.Children.Add(body);
        all.Children.Add(new Border { Height = 1, Background = Ink(D.Grey2) });
        all.Children.Add(zip);
        _card = new Border { Child = all, BorderBrush = Ink(D.Grey2), BorderThickness = new Thickness(1), CornerRadius = new CornerRadius(14), Height = 0, Opacity = 0, Visibility = Visibility.Collapsed };
        Children.Add(_card);
        Select(Math.Max(0, Array.FindIndex(Modes, m => m.Id == mode)), animate: false);
    }

    private void Select(int i, bool animate)
    {
        _value.Text = Modes[i].Name;
        AutomationProperties.SetName(_head, $"Connection: {Modes[i].Name}");
        Move(_drop, "Y", RowH * i, animate ? 380 : 0, new BackEase { EasingMode = EasingMode.EaseOut, Amplitude = 0.5 });
    }

    private void Toggle(bool open)
    {
        _open = open;
        if (open) _card.Visibility = Visibility.Visible;
        var ease = new CubicEase { EasingMode = EasingMode.EaseOut };
        Move(_turn, "Angle", open ? 180 : 0, 240, ease);
        Move(_card, "Opacity", open ? 1 : 0, 200, ease);
        Move(_card, "Height", open ? RowH * (Modes.Length + 1) + 3 : 0, 280, ease, () =>
        {
            if (!_open) _card.Visibility = Visibility.Collapsed;
            else _card.StartBringIntoView(new BringIntoViewOptions { AnimationDesired = !D.ReducedMotion });
        });
        foreach (var r in _rows) r.IsTabStop = open;
        _zip.IsTabStop = open;
    }

    private static void Move(DependencyObject target, string property, double to, int ms, EasingFunctionBase ease, Action? then = null)
    {
        var a = new DoubleAnimation { To = to, Duration = TimeSpan.FromMilliseconds(D.ReducedMotion ? 0 : ms), EasingFunction = ease, EnableDependentAnimation = true };
        Storyboard.SetTarget(a, target);
        Storyboard.SetTargetProperty(a, property);
        var s = new Storyboard();
        s.Children.Add(a);
        if (then != null) s.Completed += (_, _) => then();
        s.Begin();
    }

    private static SolidColorBrush Ink(Windows.UI.Color c) => new(c);

    private static TextBlock Text(string t, double size, Windows.UI.Color c, bool medium = false) => new()
    {
        Text = t, FontSize = size, Foreground = Ink(c), TextWrapping = TextWrapping.Wrap,
        FontWeight = medium ? Microsoft.UI.Text.FontWeights.Medium : Microsoft.UI.Text.FontWeights.Normal,
        FontFamily = (FontFamily)Application.Current.Resources["DriftText"],
    };
}
