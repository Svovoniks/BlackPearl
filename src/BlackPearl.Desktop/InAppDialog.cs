using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Documents;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Threading;

namespace BlackPearl.Desktop;

// A dialog drawn inside the app: a dimmed layer over the owner window with a card in the middle, in place of a
// separate window. It lives in a popup so it also covers the video, which draws in its own native window. The
// popup is owned by the app window and is not topmost, so it never floats over other apps and minimizes with
// the app. ShowDialog waits for an answer the way Window.ShowDialog does.
// Over the player, the owner also owns LibVLC's see-through window over the video, which holds the player's controls.
// The dialog stays above that window and dims it where the popup can't reach, so the video's controls never take its clicks.
public class InAppDialog : ContentControl
{
    private static readonly List<InAppDialog> open = [];
    public static IReadOnlyList<InAppDialog> Open => open;
    private readonly Popup popup;
    private readonly Grid layer;
    private readonly Border card;
    private readonly TextBlock heading;
    private readonly ScaleTransform scale = new(1, 1);
    private DispatcherFrame? frame;
    private IInputElement? restoreFocus;
    private Window? attached;
    private readonly List<ScrimAdorner> margins = [];
    private VideoWindows? video;
    private bool? result;
    private const double Gutter = 48, HeaderHeight = 54;

    public InAppDialog()
    {
        Focusable = false;
        // The title is a heading, so it is set in the app's display serif like the pages' headings.
        heading = new TextBlock { FontSize = 23, FontWeight = FontWeights.SemiBold, TextTrimming = TextTrimming.CharacterEllipsis, VerticalAlignment = VerticalAlignment.Center, Margin = new Thickness(0, 0, 12, 0) };
        heading.SetResourceReference(TextBlock.FontFamilyProperty, "DisplayFont");
        var close = new Button { Content = "", FontSize = 12, Margin = new Thickness(0), ToolTip = "Close (Esc)" };
        close.SetResourceReference(StyleProperty, "QuietIcon");
        AutomationProperties.SetName(close, "Close");
        close.Click += (_, _) => Close();
        var header = new DockPanel { Margin = new Thickness(0, 0, 0, 14) };
        DockPanel.SetDock(close, Dock.Right); header.Children.Add(close); header.Children.Add(heading);
        var body = new DockPanel();
        DockPanel.SetDock(header, Dock.Top); body.Children.Add(header); body.Children.Add(this);
        // The dialog is the highest stone: the deepest shadow and the roundest corners, and no outline.
        card = new Stone
        {
            Depth = StoneDepth.Dialog, CornerRadius = new CornerRadius(24), Padding = new Thickness(26, 18, 18, 24), Child = body,
            HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center,
            RenderTransformOrigin = new Point(0.5, 0.5), RenderTransform = scale
        };
        card.SetResourceReference(Border.BackgroundProperty, "Raised");
        card.SetResourceReference(TextElement.ForegroundProperty, "Ink");
        AutomationProperties.SetIsDialog(card, true);
        layer = new Grid { Children = { card } };
        layer.SetResourceReference(Panel.BackgroundProperty, "Scrim");
        TextElement.SetFontFamily(layer, new FontFamily("Segoe UI")); TextElement.SetFontSize(layer, 14);
        KeyboardNavigation.SetTabNavigation(layer, KeyboardNavigationMode.Cycle);
        KeyboardNavigation.SetControlTabNavigation(layer, KeyboardNavigationMode.Cycle);
        KeyboardNavigation.SetDirectionalNavigation(layer, KeyboardNavigationMode.Contained);
        layer.MouseLeftButtonDown += (_, e) => { if (ReferenceEquals(e.OriginalSource, layer) && CloseOnOutsideClick) { Close(); e.Handled = true; } };
        layer.KeyDown += (_, e) => { if (e.Key == Key.Escape && !e.Handled) { Close(); e.Handled = true; } };
        // A Cancel button answers "no" and closes, as it does in a window.
        AddHandler(ButtonBase.ClickEvent, new RoutedEventHandler((_, e) => { if (e.OriginalSource is Button { IsCancel: true }) DialogResult = false; }));
        // Not part of any window's tree, so keys typed here never reach the app's own shortcuts.
        popup = new Popup { Child = layer, AllowsTransparency = true, Placement = PlacementMode.Relative, StaysOpen = true, PopupAnimation = PopupAnimation.None };
        popup.Opened += (_, _) => KeepWithOwner();
    }

    public Window? Owner { get; set; }
    public string Title
    {
        get => heading.Text;
        set { heading.Text = value; AutomationProperties.SetName(card, value); }
    }
    // Panels that sit over the app close on a click outside them; questions wait for an answer.
    public bool CloseOnOutsideClick { get; set; }
    public bool IsOpen => popup.IsOpen;
    public bool? DialogResult
    {
        get => result;
        set { result = value; Close(); }
    }
    public event CancelEventHandler? Closing;
    public event EventHandler? Closed;

    public void Show()
    {
        if (popup.IsOpen) { Activate(); return; }
        var owner = Owner ?? Application.Current?.MainWindow;
        Attach(owner);
        restoreFocus = Keyboard.FocusedElement;
        open.Add(this);
        Fit();
        popup.IsOpen = true;
        if (SystemParameters.ClientAreaAnimation)
        {
            var ease = new CubicEase { EasingMode = EasingMode.EaseOut };
            layer.BeginAnimation(OpacityProperty, new DoubleAnimation(0, 1, TimeSpan.FromMilliseconds(140)));
            foreach (var scrim in margins) scrim.BeginAnimation(OpacityProperty, new DoubleAnimation(0, 1, TimeSpan.FromMilliseconds(140)));
            scale.BeginAnimation(ScaleTransform.ScaleXProperty, new DoubleAnimation(0.96, 1, TimeSpan.FromMilliseconds(180)) { EasingFunction = ease });
            scale.BeginAnimation(ScaleTransform.ScaleYProperty, new DoubleAnimation(0.96, 1, TimeSpan.FromMilliseconds(180)) { EasingFunction = ease });
        }
        // Content usually focuses its first field when loaded; otherwise focus moves to the first control.
        Dispatcher.BeginInvoke(DispatcherPriority.Input, Activate);
    }
    public bool? ShowDialog()
    {
        result = null;
        Show();
        var waiting = frame = new DispatcherFrame();
        Dispatcher.PushFrame(waiting);
        if (frame == waiting) frame = null;
        return result;
    }
    public void Activate()
    {
        if (!popup.IsOpen || layer.IsKeyboardFocusWithin) return;
        if (!MoveFocus(new TraversalRequest(FocusNavigationDirection.First))) layer.MoveFocus(new TraversalRequest(FocusNavigationDirection.First));
    }
    public void Close()
    {
        if (!popup.IsOpen) return;
        var closing = new CancelEventArgs();
        Closing?.Invoke(this, closing);
        if (closing.Cancel) return;
        Hide();
        Closed?.Invoke(this, EventArgs.Empty);
    }
    // Removes the dialog without closing it, so it can be shown again as it was.
    public void Hide()
    {
        if (!popup.IsOpen) return;
        popup.IsOpen = false;
        open.Remove(this);
        Detach();
        if (frame is not null) { frame.Continue = false; frame = null; }
        if (restoreFocus is UIElement { IsVisible: true } previous) previous.Focus();
        restoreFocus = null;
    }

    private void Attach(Window? owner)
    {
        Detach();
        attached = owner;
        popup.PlacementTarget = owner?.Content as UIElement ?? owner;
        if (owner is null) return;
        owner.SizeChanged += OwnerChanged; owner.LocationChanged += OwnerChanged; owner.StateChanged += OwnerChanged;
        owner.Activated += OwnerActivated; owner.Closing += OwnerClosing;
        video = new VideoWindows(owner, VideoWindowRaised, OwnerChanged);
    }
    private void Detach()
    {
        RemoveMargins();
        video?.Dispose(); video = null;
        if (attached is not { } owner) return;
        owner.SizeChanged -= OwnerChanged; owner.LocationChanged -= OwnerChanged; owner.StateChanged -= OwnerChanged;
        owner.Activated -= OwnerActivated; owner.Closing -= OwnerClosing;
        attached = null;
    }
    private void OwnerChanged(object? sender, EventArgs e) { if (popup.IsOpen) { Fit(); KeepWithOwner(); } }
    private void OwnerActivated(object? sender, EventArgs e) { if (popup.IsOpen && open.LastOrDefault() == this) { KeepWithOwner(); Activate(); } }
    private void OwnerClosing(object? sender, CancelEventArgs e) => Hide();
    // Activating the video's window, as focusing one of the player's controls does, lifts it over the dialog. Put the dialogs
    // back on top, and after an activation the keys back in the top one, once the focus change behind it has finished.
    private void VideoWindowRaised(bool activated)
    {
        if (!popup.IsOpen || open.LastOrDefault() != this) return;
        foreach (var dialog in open.ToArray()) dialog.KeepWithOwner();
        if (activated) Dispatcher.BeginInvoke(DispatcherPriority.Input, () => { if (popup.IsOpen && open.LastOrDefault() == this) Activate(); });
    }
    private void RemoveMargins()
    {
        foreach (var scrim in margins) AdornerLayer.GetAdornerLayer(scrim.AdornedElement)?.Remove(scrim);
        margins.Clear();
    }
    // Covers the owner's content exactly and keeps the card inside it.
    private void Fit()
    {
        var target = popup.PlacementTarget as FrameworkElement;
        var width = target is { ActualWidth: > 0 } ? target.ActualWidth : attached?.Width is double w && double.IsFinite(w) ? w : 1000;
        var height = target is { ActualHeight: > 0 } ? target.ActualHeight : attached?.Height is double h && double.IsFinite(h) ? h : 700;
        // Windows-level popups may cover at most 75% of the monitor's area, so a popup over a large window is cut off.
        // Above that the popup narrows, centred over the window, and the window dims the margins it leaves.
        var (popupWidth, popupHeight) = PopupLimit(target, width, height);
        popup.Width = popupWidth; popup.Height = popupHeight;
        MaxWidth = Math.Max(160, popupWidth - Gutter * 2 - card.Padding.Left - card.Padding.Right - 2);
        MaxHeight = Math.Max(120, popupHeight - Gutter * 2 - card.Padding.Top - card.Padding.Bottom - HeaderHeight);
        var left = (width - popupWidth) / 2; var top = (height - popupHeight) / 2;
        // Changing an offset makes the popup re-read its position after the window moves.
        popup.HorizontalOffset = popup.HorizontalOffset == left ? left + 0.01 : left;
        popup.VerticalOffset = top;
        var hole = new Rect(left, top, popupWidth, popupHeight);
        RemoveMargins();
        if (target is null || popupWidth >= width && popupHeight >= height) return;
        var brush = target.TryFindResource("Scrim") as Brush;
        // The window's own content, and the see-through window over the video, which the window's content can't draw over.
        AddMargins(target, hole, brush);
        foreach (var window in video?.Windows ?? [])
        {
            if (!window.IsVisible || window.Content is not FrameworkElement content || PresentationSource.FromVisual(content) is null) continue;
            var corner = content.PointFromScreen(target.PointToScreen(hole.TopLeft));
            AddMargins(content, new Rect(corner, hole.Size), brush);
        }
    }
    private void AddMargins(FrameworkElement surface, Rect hole, Brush? brush)
    {
        if (AdornerLayer.GetAdornerLayer(surface) is not { } adorners) return;
        var scrim = new ScrimAdorner(surface, this);
        scrim.Update(hole, brush);
        adorners.Add(scrim); margins.Add(scrim);
    }
    // The largest popup WPF will show over the window: Popup.RestrictSize keeps width × height within 75% of the
    // monitor's area, in device pixels. A pixel is left over for rounding.
    private static (double Width, double Height) PopupLimit(FrameworkElement? target, double width, double height)
    {
        if (target is null || PresentationSource.FromVisual(target) is not HwndSource source) return (width, height);
        var monitor = MonitorFromWindow(source.Handle, 2); // MONITOR_DEFAULTTONEAREST
        var info = new MonitorInfo { Size = Marshal.SizeOf<MonitorInfo>() };
        if (monitor == IntPtr.Zero || !GetMonitorInfo(monitor, ref info)) return (width, height);
        var dpi = VisualTreeHelper.GetDpi(target);
        double screenWidth = info.Monitor.Right - info.Monitor.Left, screenHeight = info.Monitor.Bottom - info.Monitor.Top;
        if (screenWidth <= 0 || screenHeight <= 0) return (width, height);
        // Dialogs need height more than width, so the popup keeps the window's height and gives up width.
        var pixelHeight = Math.Min(height * dpi.DpiScaleY, screenHeight);
        var pixelWidth = Math.Min(width * dpi.DpiScaleX, Math.Min(screenWidth, 0.75 * screenWidth * screenHeight / pixelHeight - 1));
        return (Math.Min(width, Math.Floor(pixelWidth) / dpi.DpiScaleX), Math.Min(height, Math.Floor(pixelHeight) / dpi.DpiScaleY));
    }

    // Dims the part of the owner window the popup can't cover. Clicks on it count as clicks outside the dialog and
    // never reach the window beneath.
    private sealed class ScrimAdorner : Adorner
    {
        private Rect hole;
        private Brush? brush;
        public ScrimAdorner(UIElement target, InAppDialog dialog) : base(target)
        {
            MouseLeftButtonDown += (_, e) => { if (dialog.CloseOnOutsideClick) dialog.Close(); e.Handled = true; };
            MouseRightButtonDown += (_, e) => e.Handled = true;
            MouseWheel += (_, e) => e.Handled = true;
        }
        public void Update(Rect hole, Brush? brush) { this.hole = hole; this.brush = brush; InvalidateVisual(); }
        protected override void OnRender(DrawingContext context)
        {
            var size = AdornedElement.RenderSize;
            var fill = brush ?? new SolidColorBrush(Color.FromArgb(0x80, 0, 0, 0));
            foreach (var strip in new[] {
                new Rect(0, 0, size.Width, Math.Max(0, hole.Top)), new Rect(0, Math.Min(size.Height, hole.Bottom), size.Width, Math.Max(0, size.Height - hole.Bottom)),
                new Rect(0, hole.Top, Math.Max(0, hole.Left), hole.Height), new Rect(Math.Min(size.Width, hole.Right), hole.Top, Math.Max(0, size.Width - hole.Right), hole.Height) })
                if (strip.Width > 0 && strip.Height > 0) context.DrawRectangle(fill, null, strip);
        }
    }
    private void KeepWithOwner()
    {
        if (PresentationSource.FromVisual(layer) is not HwndSource source) return;
        StayWithOwner(source.Handle, attached);
    }
    internal static void StayWithOwner(IntPtr handle, Window? owner)
    {
        if (owner is not null && new WindowInteropHelper(owner).Handle is var ownerHandle && ownerHandle != IntPtr.Zero)
            SetWindowLongPtr(handle, -8, ownerHandle); // GWLP_HWNDPARENT sets the owner of a top-level window.
        SetWindowPos(handle, new IntPtr(-2), 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010); // HWND_NOTOPMOST; no move, size or activation.
        SetWindowPos(handle, IntPtr.Zero, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010); // HWND_TOP: above the owner's other windows.
    }

    // A short notice in the corner of the owner window. It fades and rises in, waits while the pointer is over it, and
    // fades out on its own or from its close button. When the app is in the background its taskbar button flashes.
    // Returns an action that dismisses the notice early.
    public static Action Toast(Window owner, string text, TimeSpan duration)
    {
        var message = new TextBlock { Text = text, FontSize = 16, FontWeight = FontWeights.SemiBold, TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center };
        message.SetResourceReference(TextBlock.ForegroundProperty, "Ink");
        var close = new Button { Content = "", Width = 28, Height = 28, MinHeight = 0, Padding = new Thickness(0), Margin = new Thickness(10, -4, -8, 0), FontSize = 10, VerticalAlignment = VerticalAlignment.Top, ToolTip = "Dismiss" };
        close.SetResourceReference(FrameworkElement.StyleProperty, "IconButton");
        AutomationProperties.SetName(close, "Dismiss notification");
        var row = new DockPanel();
        DockPanel.SetDock(close, Dock.Right); row.Children.Add(close); row.Children.Add(message);
        var shift = new TranslateTransform();
        // A raised stone, lit along its top in the accent so it reads as news rather than a dialog.
        var toastCard = new Stone { Depth = StoneDepth.Popup, Width = 360, Padding = new Thickness(18, 14, 18, 14), CornerRadius = new CornerRadius(16), BorderThickness = new Thickness(0, 2, 0, 0), Child = row, Margin = new Thickness(16, 12, 16, 24), RenderTransform = shift };
        toastCard.SetResourceReference(Border.BackgroundProperty, "Raised");
        toastCard.SetResourceReference(Border.BorderBrushProperty, "Accent");
        TextElement.SetFontFamily(toastCard, new FontFamily("Segoe UI"));
        AutomationProperties.SetLiveSetting(message, AutomationLiveSetting.Assertive);
        var target = owner.Content as FrameworkElement;
        var toast = new Popup { Child = toastCard, AllowsTransparency = true, Placement = PlacementMode.Relative, PlacementTarget = target ?? (UIElement)owner, StaysOpen = true };
        void Place()
        {
            toastCard.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
            toast.HorizontalOffset = Math.Max(0, (target?.ActualWidth ?? owner.ActualWidth) - toastCard.DesiredSize.Width);
            toast.VerticalOffset = Math.Max(0, (target?.ActualHeight ?? owner.ActualHeight) - toastCard.DesiredSize.Height - 28);
        }
        void Moved(object? sender, EventArgs e) => Place();
        // Windows' "Show animations" setting turns the motion off; the notice then just appears and goes.
        var animate = SystemParameters.ClientAreaAnimation;
        void Animate(double opacity, double offset, TimeSpan time, IEasingFunction ease, EventHandler? done = null)
        {
            var fade = new DoubleAnimation(opacity, time) { EasingFunction = ease };
            if (done is not null) fade.Completed += done;
            toastCard.BeginAnimation(UIElement.OpacityProperty, fade);
            shift.BeginAnimation(TranslateTransform.YProperty, new DoubleAnimation(offset, time) { EasingFunction = ease });
        }
        var timer = new DispatcherTimer { Interval = duration };
        var dismissed = false;
        VideoWindows? video = null;
        void Closed() { toast.IsOpen = false; owner.SizeChanged -= Moved; owner.LocationChanged -= Moved; video?.Dispose(); }
        void Dismiss()
        {
            if (dismissed) return;
            dismissed = true; timer.Stop(); toastCard.IsHitTestVisible = false;
            if (animate && toast.IsOpen) Animate(0, 10, TimeSpan.FromMilliseconds(180), new CubicEase { EasingMode = EasingMode.EaseIn }, (_, _) => Closed());
            else Closed();
        }
        timer.Tick += (_, _) => Dismiss();
        close.Click += (_, _) => Dismiss();
        // Reading a long notice shouldn't race its timer.
        toastCard.MouseEnter += (_, _) => timer.Stop();
        toastCard.MouseLeave += (_, _) => { if (!dismissed) timer.Start(); };
        void Raise() { if (toast.IsOpen && PresentationSource.FromVisual(toastCard) is HwndSource source) StayWithOwner(source.Handle, owner); }
        toast.Opened += (_, _) => Raise();
        // A click on the video activates the player's see-through window, which would cover the notice and take its clicks.
        video = new VideoWindows(owner, _ => Raise());
        owner.SizeChanged += Moved; owner.LocationChanged += Moved;
        if (animate) { toastCard.Opacity = 0; shift.Y = 14; }
        Place(); toast.IsOpen = true; timer.Start();
        if (animate) Animate(1, 0, TimeSpan.FromMilliseconds(240), new CubicEase { EasingMode = EasingMode.EaseOut });
        FlashUntilActive(owner);
        return Dismiss;
    }
    // LibVLC draws the video in a native window and puts the player's controls over it in a see-through window the owner
    // owns. Activating or raising that window, as a click on the video does, lifts it over the owner's other windows, so a
    // popup over the player watches it and goes back on top. True tells an activation from another move up the stack.
    private sealed class VideoWindows : IDisposable
    {
        public readonly List<Window> Windows = [];
        private readonly List<HwndSource> sources = [];
        private readonly Action<bool> raised;
        private readonly EventHandler? moved;
        public VideoWindows(Window owner, Action<bool> raised, EventHandler? moved = null)
        {
            this.raised = raised; this.moved = moved;
            foreach (Window window in owner.OwnedWindows)
            {
                if (window.GetType().Assembly != typeof(LibVLCSharp.WPF.VideoView).Assembly) continue;
                Windows.Add(window);
                window.Activated += Activated;
                if (moved is not null) { window.SizeChanged += Resized; window.LocationChanged += moved; }
                if (PresentationSource.FromVisual(window) is HwndSource source) { source.AddHook(Message); sources.Add(source); }
            }
        }
        private void Activated(object? sender, EventArgs e) => raised(true);
        private void Resized(object? sender, SizeChangedEventArgs e) => moved?.Invoke(sender, e);
        private IntPtr Message(IntPtr hwnd, int message, IntPtr wParam, IntPtr lParam, ref bool handled)
        {
            // WINDOWPOS.flags follows two handles and four ints; without SWP_NOZORDER the window changed its place in the stack.
            if (message == 0x0047 /* WM_WINDOWPOSCHANGED */ && (Marshal.ReadInt32(lParam, IntPtr.Size * 2 + 16) & 0x0004) == 0)
                Dispatcher.CurrentDispatcher.BeginInvoke(() => raised(false));
            return IntPtr.Zero;
        }
        public void Dispose()
        {
            foreach (var window in Windows)
            {
                window.Activated -= Activated;
                if (moved is not null) { window.SizeChanged -= Resized; window.LocationChanged -= moved; }
            }
            foreach (var source in sources) source.RemoveHook(Message);
            Windows.Clear(); sources.Clear();
        }
    }

    // Flashes the window's taskbar button until it comes to the front, when it is not already there.
    internal static void FlashUntilActive(Window owner)
    {
        var handle = new WindowInteropHelper(owner).Handle;
        if (owner.IsActive || handle == IntPtr.Zero) return;
        var flash = new FlashInfo { Size = (uint)Marshal.SizeOf<FlashInfo>(), Window = handle, Flags = 0x3 | 0xC, Count = 0, Timeout = 0 }; // all, until foreground
        FlashWindowEx(ref flash);
    }

    [StructLayout(LayoutKind.Sequential)]
    private struct FlashInfo { public uint Size; public IntPtr Window; public uint Flags; public uint Count; public uint Timeout; }
    [StructLayout(LayoutKind.Sequential)]
    private struct NativeRect { public int Left, Top, Right, Bottom; }
    [StructLayout(LayoutKind.Sequential)]
    private struct MonitorInfo { public int Size; public NativeRect Monitor; public NativeRect Work; public uint Flags; }
    [DllImport("user32.dll")] private static extern IntPtr MonitorFromWindow(IntPtr window, uint flags);
    [DllImport("user32.dll")] private static extern bool GetMonitorInfo(IntPtr monitor, ref MonitorInfo info);
    [DllImport("user32.dll")] private static extern bool FlashWindowEx(ref FlashInfo info);
    [DllImport("user32.dll")] private static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
    [DllImport("user32.dll", EntryPoint = "SetWindowLongPtrW")] private static extern IntPtr SetWindowLongPtr(IntPtr window, int index, IntPtr value);
}
