using System.Diagnostics;
using System.Numerics;
using Microsoft.Graphics.Canvas;
using Microsoft.Graphics.Canvas.Effects;
using Microsoft.Graphics.Canvas.UI.Xaml;
using Microsoft.UI.Input;
using Microsoft.UI.Xaml;
using Microsoft.UI.Xaml.Automation;
using Microsoft.UI.Xaml.Controls;
using Microsoft.UI.Xaml.Input;
using Microsoft.UI.Xaml.Media;
using Windows.Foundation;
using D = Drift.Design.Design;
using Path = Microsoft.UI.Xaml.Shapes.Path;

namespace Drift;

/// Home's Send button, as on the phone (Ui.kt, SendPill). Send picks files at once. Its chevron, or a drag
/// to the right, offers Files and Folder the ink way: a drop buds off the end of the pill, stretches,
/// snaps free and swells into Folder. × or a drag to the left runs it backwards. One value drives it all,
/// 0 (one pill) to 1 (two), and a drag moves that value directly.
public sealed class SendPill : Grid
{
    private const float H = 37, Bleed = 14;
    private readonly CanvasControl _ink = new() { ClearColor = Microsoft.UI.Colors.Transparent, IsHitTestVisible = false };
    private readonly Canvas _labels = new() { IsHitTestVisible = false };
    private readonly Canvas _hits = new();
    private readonly TextBlock _send, _files, _folder;
    private readonly Grid _arrow;
    private readonly Button _left, _right, _close;
    private readonly float _sendW, _filesW, _folderW;
    private readonly Stopwatch _clock = Stopwatch.StartNew();
    private double _k, _v, _last;
    private bool _open, _running, _pressed, _dragging;
    private double _pressX, _pressK;

    /// The part the keyboard lands on.
    public Button Main => _left;

    public SendPill(Action files, Action folder)
    {
        Height = H;
        HorizontalAlignment = HorizontalAlignment.Left;
        Background = new SolidColorBrush(Microsoft.UI.Colors.Transparent); // the gaps can be dragged too
        (_send, _sendW) = Label("Send");
        (_files, _filesW) = Label("Files");
        (_folder, _folderW) = Label("Folder");

        _arrow = new Grid { Width = 34, Height = H };
        _arrow.Children.Add(new Microsoft.UI.Xaml.Shapes.Rectangle { Width = 1, Height = 15, Fill = new SolidColorBrush(D.Bg), Opacity = 0.25, HorizontalAlignment = HorizontalAlignment.Left, VerticalAlignment = VerticalAlignment.Center });
        _arrow.Children.Add(Line("M0,0 L4,4 L8,0", D.Bg, 1.5, new Thickness(0, 1, 3, 0)));
        _labels.Children.Add(_arrow);

        _left = Hit("Send files", () => { Go(false); files(); });
        _right = Hit("Send files or a folder", () => { if (_open) { Go(false); folder(); } else Go(true); });
        _close = Hit("Back to Send", () => Go(false));
        _close.Width = 34;
        _close.CornerRadius = new CornerRadius(H / 2);
        _close.Content = Line("M0,0 L8,8 M8,0 L0,8", D.Grey1, 1.4, default);
        foreach (var b in new[] { _left, _right, _close }) _hits.Children.Add(b);

        // One size for the whole move (a surface that resizes shows a stretched frame), in a Canvas so
        // it may stick out: blur, bulge and all.
        _ink.Width = Math.Max(_sendW + 64, _filesW + _folderW + 80 + 30) + Bleed * 2;
        _ink.Height = H + Bleed * 2;
        Canvas.SetLeft(_ink, -Bleed); Canvas.SetTop(_ink, -Bleed);
        _ink.Draw += OnDraw;
        var under = new Canvas { IsHitTestVisible = false };
        under.Children.Add(_ink);
        Children.Add(under);
        Children.Add(_labels);
        Children.Add(_hits);

        // The buttons take the pointer for their clicks, so listen for the drag even when they have.
        AddHandler(PointerPressedEvent, new PointerEventHandler((_, e) =>
        {
            _pressed = true; _dragging = false;
            _pressX = e.GetCurrentPoint(this).Position.X; _pressK = _k;
        }), true);
        AddHandler(PointerMovedEvent, new PointerEventHandler((_, e) =>
        {
            if (!_pressed) return;
            var dx = e.GetCurrentPoint(this).Position.X - _pressX;
            if (!_dragging && Math.Abs(dx) < 6) return;
            _dragging = true;
            Stop();
            _k = Math.Clamp(_pressK + dx / 96, 0, 1); _v = 0;
            Place();
        }), true);
        var release = new PointerEventHandler((_, _) =>
        {
            if (!_pressed) return;
            _pressed = false;
            if (_dragging) Go(_open ? _k > 0.75 : _k > 0.25);
        });
        AddHandler(PointerReleasedEvent, release, true);
        AddHandler(PointerCaptureLostEvent, release, true);
        Unloaded += (_, _) => { Stop(); _k = 0; _v = 0; _open = false; _pressed = false; Place(); };
        Place();
    }

    private Button Hit(string name, Action click)
    {
        var b = new Button { Style = (Style)Application.Current.Resources["Bare"], Height = H, Width = 10, CornerRadius = new CornerRadius(H / 2) };
        AutomationProperties.SetName(b, name);
        b.Click += (_, _) => { if (!_dragging) click(); };
        return b;
    }

    private (TextBlock, float) Label(string text)
    {
        var t = new TextBlock { Text = text, FontSize = 13, FontWeight = Microsoft.UI.Text.FontWeights.Medium, Foreground = new SolidColorBrush(D.Bg), FontFamily = (FontFamily)Application.Current.Resources["DriftText"] };
        t.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
        Canvas.SetTop(t, (H - 1 - t.DesiredSize.Height) / 2);
        _labels.Children.Add(t);
        return (t, (float)t.DesiredSize.Width);
    }

    private static Path Line(string data, Windows.UI.Color c, double width, Thickness margin) => new()
    {
        Data = (Geometry)Microsoft.UI.Xaml.Markup.XamlBindingHelper.ConvertValue(typeof(Geometry), data),
        Stroke = new SolidColorBrush(c), StrokeThickness = width, StrokeStartLineCap = PenLineCap.Round, StrokeEndLineCap = PenLineCap.Round, StrokeLineJoin = PenLineJoin.Round,
        HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center, Margin = margin,
    };

    // ------------------------------------------------------------------ motion

    private void Go(bool open)
    {
        _open = open;
        AutomationProperties.SetName(_right, open ? "Send a folder" : "Send files or a folder");
        if (D.ReducedMotion) { Stop(); _k = open ? 1 : 0; _v = 0; Place(); return; }
        if (_running) return;
        _running = true;
        _last = _clock.Elapsed.TotalSeconds;
        CompositionTarget.Rendering += OnFrame;
    }

    private void Stop()
    {
        if (!_running) return;
        _running = false;
        CompositionTarget.Rendering -= OnFrame;
    }

    /// The phone's springs: loose on the way out, nearly critical on the way back.
    private void OnFrame(object? sender, object e)
    {
        var now = _clock.Elapsed.TotalSeconds;
        var dt = Math.Min(now - _last, 0.05);
        _last = now;
        var target = _open ? 1.0 : 0.0;
        var w = 2 * Math.PI / (_open ? 0.76 : 0.62);
        var z = _open ? 0.66 : 0.95;
        for (var i = 0; i < 4; i++) // small steps, so a slow frame can't make it unstable
        {
            _v += (-w * w * (_k - target) - 2 * z * w * _v) * dt / 4;
            _k += _v * dt / 4;
        }
        if (Math.Abs(_k - target) < 0.001 && Math.Abs(_v) < 0.01) { _k = target; _v = 0; Stop(); }
        Place();
    }

    // ------------------------------------------------------------------ shape

    private float S => (float)Math.Clamp(_k, 0, 1);
    private float Phase(float from, float to) { var t = Math.Clamp((S - from) / (to - from), 0, 1); return t * t * (3 - 2 * t); }
    private static float Mix(float a, float b, float t) => a + (b - a) * t;

    private (float leftEnd, float dropX, float half, float tall) Shape()
    {
        float whole = _sendW + 64, left = _filesW + 36, right = _folderW + 36;
        var swell = Phase(0.5f, 1);
        return (
            Mix(whole, left, Phase(0, 0.55f)),
            Mix(Mix(whole - 19, left + 33, Phase(0.05f, 0.62f)), left + 8 + right / 2, swell),
            Mix(12, right / 2, swell) + Math.Max(0, (float)_k - 1) * 26, // the spring's overshoot, as a bulge
            Mix(12, H / 2, swell));
    }

    private void Place()
    {
        var (leftEnd, dropX, half, _) = Shape();
        var whole = _sendW + 64;
        var total = Math.Max(leftEnd, dropX + half);
        _send.Opacity = _arrow.Opacity = 1 - Phase(0, 0.3f);
        _files.Opacity = Phase(0.35f, 0.7f);
        _folder.Opacity = Phase(0.74f, 1);
        Canvas.SetLeft(_send, 18); Canvas.SetLeft(_files, 18);
        Canvas.SetLeft(_folder, dropX - _folderW / 2);
        Canvas.SetLeft(_arrow, whole - 34);

        var split = _open ? _filesW + 36 : whole - 34;
        _left.Width = split;
        Canvas.SetLeft(_right, _open ? split + 8 : split);
        _right.Width = Math.Max(1, total - split - (_open ? 8 : 0));
        var x = Phase(0.85f, 1);
        _close.Opacity = x;
        _close.Visibility = x > 0 ? Visibility.Visible : Visibility.Collapsed;
        Canvas.SetLeft(_close, total + 4);
        Width = total + (x > 0 ? 38 : 0);
        _ink.Invalidate();
    }

    private void OnDraw(CanvasControl c, CanvasDrawEventArgs args)
    {
        var (leftEnd, dropX, half, tall) = Shape();
        void Shapes(CanvasDrawingSession ds)
        {
            ds.FillRoundedRectangle(Bleed, Bleed, leftEnd, H, H / 2, H / 2, D.Fg);
            if (S > 0) ds.FillRoundedRectangle(Bleed + dropX - half, Bleed + H / 2 - tall, half * 2, tall * 2, tall, tall, D.Fg);
        }
        // Ink's recipe (blur, then keep what's over half) joins the drop to the pill. It fades to nothing at
        // both ends, where the edges are the plain shapes'.
        var goo = Math.Clamp(Math.Min(S, 1 - S) * 7, 0, 1);
        if (goo < 0.02f) { Shapes(args.DrawingSession); return; }
        using var list = new CanvasCommandList(c);
        using (var ds = list.CreateDrawingSession()) Shapes(ds);
        using var blur = new GaussianBlurEffect { Source = list, BlurAmount = 4.6f * goo };
        // as the blur fades, so does the contrast: at full strength it would leave a jagged edge
        var sharp = 1 + 11 * goo;
        using var edge = new ColorMatrixEffect
        {
            Source = blur, ClampOutput = true,
            ColorMatrix = new Matrix5x4 { M44 = sharp, M54 = -(sharp - 1) / 2 }, // alpha only: the shape as a mask
        };
        using var colour = new ColorSourceEffect { Color = D.Fg };
        using var ink = new AlphaMaskEffect { Source = colour, AlphaMask = edge };
        args.DrawingSession.DrawImage(ink);
    }
}
