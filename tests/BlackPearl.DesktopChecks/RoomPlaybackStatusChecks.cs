using System.Reflection;
using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using BlackPearl.Core;
using BlackPearl.Desktop;

// Room messages show as pills in the player's top-left corner instead of a box over the middle of the picture.
static class RoomPlaybackStatusChecks
{
    public static void Run(bool screenshots = false)
    {
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        var window = new MainWindow();
        var client = new RoomClient();
        var roomField = typeof(MainWindow).GetField("room", flags)!;
        var update = typeof(MainWindow).GetMethod("UpdateRoomPlaybackStatus", flags)!;
        var notices = (StackPanel)window.FindName("RoomNotices");
        var subtitle = (TextBlock)window.FindName("RoomSubtitle");
        var controls = (Border)window.FindName("PlaybackControls");
        var header = (Border)window.FindName("RoomHeader");
        var titleChip = (Border)window.FindName("RoomTitleChip");
        var empty = (Border)window.FindName("PlayerEmpty");
        var play = (Button)window.FindName("PlayButton");
        var media = new SharedMedia("movie", "Movie", 1024, ".avi");
        Participant[] people = [new("host", "Alex", true, true, true), new("guest", "Sam", false, true, true)];
        var state = new PlaybackState(1, media.Id, false, 3000, 0, RequestedPlaying: false, Stop: new("paused", "guest", "Sam"));
        var snapshot = new RoomSnapshot(people, media, state, true);
        void Apply(RoomSnapshot value)
        {
            typeof(RoomClient).GetProperty("Snapshot")!.SetValue(client, value);
            // The playback the app follows, which decides whether the room wants to play.
            typeof(MainWindow).GetField("target", flags)!.SetValue(window, value.Playback);
            update.Invoke(window, null);
        }
        void Check(bool value, string name)
        {
            if (!value) throw new Exception("FAIL: " + name);
            Console.WriteLine("PASS: " + name);
        }
        Border[] Pills() => notices.Children.OfType<Border>().Where(p => p.Tag is string).ToArray();
        string? Pill(string key) => Pills().FirstOrDefault(p => (string)p.Tag == key) is { } pill ? AutomationProperties.GetName(pill) : null;
        void Show(string key, string text, double seconds) =>
            typeof(MainWindow).GetMethod("RoomMessage", flags)!.Invoke(window, [key, text, seconds, Activator.CreateInstance(typeof(MainWindow).GetNestedType("RoomNoticeMark", flags)!), false]);
        void Pump(int milliseconds)
        {
            var frame = new DispatcherFrame();
            var timer = new DispatcherTimer { Interval = TimeSpan.FromMilliseconds(milliseconds) };
            timer.Tick += (_, _) => { timer.Stop(); frame.Continue = false; };
            timer.Start(); Dispatcher.PushFrame(frame);
        }
        // The window is never shown, so it and the overlay window's content are laid out by hand.
        void Layout()
        {
            var root = (FrameworkElement)window.Content; var size = new Size(1280, 810);
            root.Measure(size); root.Arrange(new Rect(size)); root.UpdateLayout();
            var frame = (FrameworkElement)window.FindName("VideoFrame"); var overlay = (FrameworkElement)window.FindName("PlayerOverlay");
            overlay.Measure(frame.RenderSize); overlay.Arrange(new Rect(frame.RenderSize)); overlay.UpdateLayout();
        }
        try
        {
            roomField.SetValue(window, client);
            typeof(RoomClient).GetProperty("Identity")!.SetValue(client, new Welcome("room", "host", true, [], false));
            typeof(MainWindow).GetMethod("ShowPage", flags)!.Invoke(window, ["Room"]);
            empty.Visibility = Visibility.Collapsed;
            controls.Visibility = Visibility.Visible;
            Apply(snapshot);
            Layout();
            Check(Pill("playback") == "Sam paused at 00:03" && subtitle.Text == "Paused by Sam",
                "someone else's pause shows as a pill naming them and the position, and the title line keeps it");
            Check(window.FindName("RoomPlaybackNotice") is null, "no box is drawn over the middle of the picture");
            Check(notices.HorizontalAlignment == HorizontalAlignment.Left && notices.VerticalAlignment == VerticalAlignment.Top && !notices.IsHitTestVisible,
                "the pills sit in the top-left corner and let clicks through to the video");
            Check(Math.Abs(notices.Margin.Top - (header.Padding.Top + titleChip.ActualHeight + 6)) < 0.01 && notices.Margin.Left == header.Padding.Left,
                "with the bars showing, the pills sit under the title");
            Apply(snapshot with { Playback = state with { Stop = new("paused", "host", "Alex") } });
            Check(Pill("playback") is null && subtitle.Text == "Paused by Alex", "this app's own pause shows no pill; the title line still says it");
            Apply(snapshot);
            if (screenshots) { ((TextBlock)window.FindName("RoomHeading")).Text = "Movie night"; ((TextBlock)window.FindName("PlaybackTime")).Text = "12:34 / 01:42:00"; Save(window, "paused"); }

            var buffering = snapshot with { People = people.Select(p => p with { Ready = p.IsHost }).ToArray(),
                Playback = state with { RequestedPlaying = true, Stop = new("buffering") } };
            Apply(buffering);
            Check(Pill("playback") == "Waiting for Sam to buffer Resumes on its own" && play.Content is FrameworkElement,
                "a buffering wait shows who the room waits for, and the play button spins");
            if (screenshots) Save(window, "buffering");
            // Loading is a wait while the room is paused: a click on the button plays, so it says so.
            Apply(snapshot with { People = people.Select(p => p with { Ready = p.IsHost }).ToArray(), Playback = state with { Stop = new("loading") } });
            Check(Pill("playback") == "Loading video…" && play.Content is "" && play.ToolTip as string == "Play (Space)",
                "a wait while the room is paused keeps the Play glyph and says Play");
            Apply(buffering);
            Check(play.Content is FrameworkElement && play.ToolTip as string == "Waiting for Sam to buffer · Pause (Space)", "a wait while the room wants to play spins and still says Pause");
            CheckSpinnerRunsOnlyOnScreen(window, Check);

            typeof(MainWindow).GetField("fullscreen", flags)!.SetValue(window, true);
            controls.Visibility = Visibility.Collapsed;
            Layout();
            Check(Pill("playback") is not null && notices.Margin.Top == header.Padding.Top && controls.Visibility == Visibility.Collapsed,
                "with the bars hidden, the wait takes the title's place without waking the bars");
            Show("voice", "Microphone muted", 5);
            Show("left:Jo", "Jo disconnected", 5);
            Show("left:Kim", "Kim disconnected", 5);
            Check(Pills().Length == 3 && Pill("playback") is not null && Pill("voice") is null && (string)Pills()[0].Tag == "left:Kim",
                "at most three pills show, newest first; the oldest message that fades makes room and the wait stays");
            if (screenshots)
            {
                Save(window, "fullscreen-stack");
                var mark = typeof(MainWindow).GetNestedType("RoomNoticeMark", flags)!;
                void Marked(string key, string text, string? person, string? glyph) => typeof(MainWindow).GetMethod("RoomMessage", flags)!.Invoke(window,
                    [key, text, 30.0, Activator.CreateInstance(mark, [person, glyph, false, false, null]), false]);
                Marked("voice", "Windows audio isn't working right now, so voice chat could not start. Restarting your PC usually fixes it.", null, "");
                Marked("left:Jo", "Jo disconnected", "Jo", null);
                Save(window, "fullscreen-marks");
                Save(window, "short-window", new Size(900, 560));
                Show("left:Jo", "Jo disconnected", 5); Show("left:Kim", "Kim disconnected", 5);
            }
            var pip = typeof(MainWindow).GetField("pictureInPicture", flags)!;
            pip.SetValue(window, true);
            typeof(MainWindow).GetMethod("PlaceRoomNotices", flags)!.Invoke(window, null);
            if (screenshots) Save(window, "picture-in-picture", new Size(420, 236));
            Check(Pills().Count(p => p.Visibility == Visibility.Visible) == 1 && Pills()[0].Visibility == Visibility.Visible,
                "picture in picture shows only the newest message");
            pip.SetValue(window, false);
            typeof(MainWindow).GetMethod("PlaceRoomNotices", flags)!.Invoke(window, null);
            Check(Pills().All(p => p.Visibility == Visibility.Visible), "the full player shows every message again");
            Show("left:Kim", "Kim disconnected again", 5);
            Check(Pills().Length == 3 && (string)Pills()[0].Tag == "left:Kim" && Pill("left:Kim") == "Kim disconnected again", "a message with the same key replaces the old one in place");
            Show("voice", "Microphone on", 0.2);
            Pump(800);
            Check(Pill("voice") is null, "a message fades on its own");
            Apply(snapshot with { Playback = state with { Stop = new("stopped", "guest", "Sam") } });
            Check(Pill("playback") == "Sam stopped the video", "explicit Stop has its own pill");
            Apply(snapshot);
            Apply(snapshot with { Playback = state with { Revision = 2, Playing = true, RequestedPlaying = true, Stop = null, StartedBy = new("guest", "Sam") } });
            Check(Pill("playback") is null && Pill("resumed") == "Sam resumed" && subtitle.Text.Contains("Movie") && play.Content is string,
                "resuming removes the pause pill, says who resumed, and gives the play button its glyph back");
            Apply(snapshot with { Playback = state with { Revision = 3, Stop = new("paused", "guest", "Sam") } });
            Apply(snapshot with { Playback = state with { Revision = 4, Playing = true, RequestedPlaying = true, Stop = null, StartedBy = new("host", "Alex") } });
            Check(Pill("resumed") is null, "this app's own resume shows no pill");
            Apply(snapshot with { Playback = state with { Revision = 5, Playing = true, RequestedPlaying = true, Stop = null, Seek = true, StartedBy = new("guest", "Sam") } });
            Check(Pill("resumed") is null, "a seek while playing is not a resume");

            empty.Visibility = Visibility.Visible;
            Apply(snapshot);
            Check(Pill("playback") is null, "an empty player shows no stale pause pill");
            Apply(snapshot with { Playback = state with { Revision = 6, Playing = true, RequestedPlaying = true, Stop = null, StartedBy = new("guest", "Sam") } });
            Check(Pill("resumed") is null, "an empty player shows nobody resuming");
            empty.Visibility = Visibility.Collapsed;
            Apply(snapshot);
            roomField.SetValue(window, null);
            update.Invoke(window, null);
            Check(Pill("playback") is null, "leaving a room takes the pause pill away for local playback");
        }
        finally
        {
            roomField.SetValue(window, null);
            typeof(MainWindow).GetField("fullscreen", flags)!.SetValue(window, false);
            client.DisposeAsync().AsTask().GetAwaiter().GetResult();
            window.Close();
        }
    }

    // A forever animation keeps the app drawing frames while it runs, so a spinner turns only while it is on screen:
    // not before it is shown, not once hidden, and not once it leaves the window.
    private static void CheckSpinnerRunsOnlyOnScreen(MainWindow owner, Action<bool, string> check)
    {
        var make = typeof(MainWindow).GetMethod("RoomNoticeSpinner", BindingFlags.Instance | BindingFlags.NonPublic)!;
        var spinner = (Grid)make.Invoke(owner, [Brushes.White, 16.0, 12.0])!;
        var turn = (RotateTransform)spinner.Children.OfType<System.Windows.Shapes.Path>().Single().RenderTransform;
        var animates = SystemParameters.ClientAreaAnimation;
        void Settle() => Dispatcher.CurrentDispatcher.Invoke(() => { }, DispatcherPriority.ApplicationIdle);
        check(!turn.HasAnimatedProperties, "a spinner that is not on screen does not turn");
        var host = new Window { Left = -20000, Top = 0, Width = 80, Height = 80, ShowActivated = false, ShowInTaskbar = false, WindowStyle = WindowStyle.None, Content = spinner };
        try
        {
            host.Show(); Settle();
            check(turn.HasAnimatedProperties == animates, animates ? "a spinner on screen turns" : "a spinner stands still when Windows' animations are off");
            spinner.Visibility = Visibility.Collapsed; Settle();
            check(!turn.HasAnimatedProperties, "a hidden spinner stops turning");
            spinner.Visibility = Visibility.Visible; Settle();
            host.Content = null; Settle();
            check(!turn.HasAnimatedProperties, "a spinner taken out of the window stops turning");
        }
        finally { host.Close(); }
    }

    // Sets the scaling on the top of the element's tree, and measures and draws everything in it afresh.
    private static void Rescale(Visual element, double scale)
    {
        DependencyObject top = element;
        while (VisualTreeHelper.GetParent(top) is { } parent) top = parent;
        VisualTreeHelper.SetRootDpi((Visual)top, new DpiScale(scale, scale));
        void Refresh(DependencyObject node)
        {
            if (node is UIElement each) { each.InvalidateMeasure(); each.InvalidateVisual(); }
            for (var i = 0; i < VisualTreeHelper.GetChildrenCount(node); i++) Refresh(VisualTreeHelper.GetChild(node, i));
        }
        Refresh(top);
    }

    // Draws the window and the player's overlay, which VideoView hosts in a separate native window, at each common scaling.
    private static void Save(MainWindow window, string name, Size? windowSize = null)
    {
        RenderOptions.ProcessRenderMode = System.Windows.Interop.RenderMode.SoftwareOnly;
        var root = (FrameworkElement)window.Content;
        var size = windowSize ?? new Size(1280, 810);
        foreach (var scale in new[] { 1.0, 1.25, 1.5, 1.75 })
        {
            Rescale(root, scale);
            root.Measure(size); root.Arrange(new Rect(new Point(), size)); root.UpdateLayout();
            var pixels = (int)Math.Round(size.Width * scale); var rows = (int)Math.Round(size.Height * scale);
            var bitmap = new RenderTargetBitmap(pixels, rows, 96 * scale, 96 * scale, PixelFormats.Pbgra32);
            bitmap.Render(root);
            var frame = (FrameworkElement)window.FindName("VideoFrame");
            var overlay = (FrameworkElement)window.FindName("PlayerOverlay");
            Rescale(overlay, scale);
            var bounds = frame.TransformToAncestor(root).TransformBounds(new Rect(new Point(), frame.RenderSize));
            overlay.Measure(bounds.Size); overlay.Arrange(new Rect(new Point(), bounds.Size)); overlay.UpdateLayout();
            var overlayBitmap = new RenderTargetBitmap((int)Math.Ceiling(bounds.Width * scale), (int)Math.Ceiling(bounds.Height * scale), 96 * scale, 96 * scale, PixelFormats.Pbgra32);
            overlayBitmap.Render(overlay);
            var visual = new DrawingVisual();
            using (var drawing = visual.RenderOpen())
            {
                drawing.DrawImage(bitmap, new Rect(new Point(), size));
                // A bright, varied picture stands in for the video, so the pills are seen over one.
                drawing.DrawRectangle(new LinearGradientBrush(Color.FromRgb(0x2A, 0x35, 0x50), Color.FromRgb(0xE9, 0xB0, 0x7A), 90), null, bounds);
                drawing.DrawImage(overlayBitmap, bounds);
            }
            var capture = new RenderTargetBitmap(pixels, rows, 96 * scale, 96 * scale, PixelFormats.Pbgra32); capture.Render(visual);
            var encoder = new PngBitmapEncoder(); encoder.Frames.Add(BitmapFrame.Create(capture));
            var directory = Path.GetFullPath("artifacts/room-playback-preview"); Directory.CreateDirectory(directory);
            var file = Path.Combine(directory, $"{name}-{scale * 100:0}.png");
            using (var output = File.Create(file)) encoder.Save(output);
            Console.WriteLine("Screenshot: " + file);
        }
    }
}
