using System.IO;
using System.Net;
using System.Net.Http;
using System.Reflection;
using System.Text;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Input;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Threading;
using BlackPearl.Core;
using BlackPearl.Desktop;

// The Subtitles online dialog against a stand-in for OpenSubtitles: its results, empty and error states fit short
// windows with Download in view, and Download saves the file beside the video and closes.
static class SubtitleSearchChecks
{
    private struct NativeRect { public int Left, Top, Right, Bottom; }
    [System.Runtime.InteropServices.DllImport("user32.dll")] private static extern bool GetWindowRect(IntPtr window, out NativeRect rect);
    private struct NativePoint { public int X, Y; }
    [System.Runtime.InteropServices.DllImport("user32.dll")] private static extern IntPtr WindowFromPoint(NativePoint point);
    [System.Runtime.InteropServices.DllImport("user32.dll")] private static extern IntPtr GetAncestor(IntPtr window, uint flags);
    [System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
    private static extern int GetClassName(IntPtr window, StringBuilder name, int capacity);
    [System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)]
    private static extern int GetWindowText(IntPtr window, StringBuilder text, int capacity);
    [System.Runtime.InteropServices.DllImport("user32.dll")] private static extern IntPtr SetActiveWindow(IntPtr window);
    [System.Runtime.InteropServices.DllImport("user32.dll")] private static extern bool SetWindowPos(IntPtr window, IntPtr after, int x, int y, int width, int height, uint flags);
    [System.Runtime.InteropServices.DllImport("user32.dll")] private static extern IntPtr GetWindow(IntPtr window, uint command);
    // Whether the first window is above the second in the stack of windows.
    static bool Above(IntPtr window, IntPtr other)
    {
        for (var next = GetWindow(window, 2); next != IntPtr.Zero; next = GetWindow(next, 2)) if (next == other) return true;
        return false;
    }
    [System.Runtime.InteropServices.DllImport("user32.dll")] private static extern bool IsWindowEnabled(IntPtr window);
    [System.Runtime.InteropServices.DllImport("user32.dll")] private static extern bool PostMessage(IntPtr window, int message, IntPtr wParam, IntPtr lParam);
    private delegate bool EnumWindowsProc(IntPtr window, IntPtr parameter);
    [System.Runtime.InteropServices.DllImport("user32.dll")] private static extern bool EnumThreadWindows(int thread, EnumWindowsProc callback, IntPtr parameter);
    [System.Runtime.InteropServices.DllImport("kernel32.dll")] private static extern int GetCurrentThreadId();
    // A Windows dialog, such as the file picker, owned by this window.
    static IntPtr OwnedDialog(IntPtr owner)
    {
        var found = IntPtr.Zero;
        EnumThreadWindows(GetCurrentThreadId(), (candidate, _) =>
        {
            if (GetWindow(candidate, 4 /* GW_OWNER */) == owner && ClassName(candidate).StartsWith("#32770", StringComparison.Ordinal)) { found = candidate; return false; }
            return true;
        }, IntPtr.Zero);
        return found;
    }
    static bool HasText(Visual node, string text)
    {
        if (node is TextBlock block && block.Text == text) return true;
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(node); i++) if (VisualTreeHelper.GetChild(node, i) is Visual child && HasText(child, text)) return true;
        return false;
    }
    static string ClassName(IntPtr window)
    {
        var name = new StringBuilder(256); GetClassName(window, name, name.Capacity);
        var title = new StringBuilder(256); GetWindowText(window, title, title.Capacity);
        return $"{name} “{title}” ({window})";
    }

    sealed class Api(Func<HttpRequestMessage, HttpResponseMessage> respond) : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct) => Task.FromResult(respond(request));
    }
    static HttpResponseMessage Json(JsonNode body, HttpStatusCode status = HttpStatusCode.OK) =>
        new(status) { Content = new StringContent(body.ToJsonString(), Encoding.UTF8, "application/json") };
    static JsonObject Result(int id, string language, string release, int downloads, bool hash = false, bool hi = false, bool machine = false, bool trusted = false) => new()
    {
        ["id"] = id.ToString(), ["attributes"] = new JsonObject
        {
            ["subtitle_id"] = id.ToString(), ["language"] = language, ["download_count"] = downloads, ["hearing_impaired"] = hi, ["machine_translated"] = machine,
            ["from_trusted"] = trusted, ["moviehash_match"] = hash, ["fps"] = 23.976, ["release"] = release, ["upload_date"] = "2021-10-22T10:00:00Z",
            ["feature_details"] = new JsonObject { ["title"] = "Dune", ["year"] = 2021 },
            ["files"] = new JsonArray(new JsonObject { ["file_id"] = 1000 + id, ["file_name"] = release })
        }
    };
    static readonly JsonObject Found = new()
    {
        ["data"] = new JsonArray(
            Result(1, "en", "Dune.Part.One.2021.2160p.UHD.BluRay.REMUX.HDR.HEVC.Atmos-EPSiLON", 120_004, hash: true, trusted: true),
            Result(2, "en", "Dune.2021.1080p.WEBRip.x264-RARBG", 98_310),
            Result(3, "en", "Dune.2021.1080p.HMAX.WEB-DL.DDP5.1.Atmos.x264-EVO.with.a.very.long.release.name.that.has.to.wrap.inside.the.dialog", 41_877, hi: true),
            Result(4, "pt-br", "Dune.2021.1080p.WEBRip.x264-RARBG", 12_022),
            Result(5, "en", "Dune 2021 HDRip", 2_011, machine: true),
            Result(6, "en", "Dune.2021.720p.HMAX.WEB-DL", 1_001),
            Result(7, "en", "Dune.2021.IMAX.1080p", 999),
            Result(8, "en", "Dune.2021.REPACK.2160p", 400))
    };

    public static async Task Run(MainWindow window, string directory, Action<bool, string> check)
    {
        static void Settle() { var frame = new DispatcherFrame(); Dispatcher.CurrentDispatcher.BeginInvoke(DispatcherPriority.ContextIdle, () => frame.Continue = false); Dispatcher.PushFrame(frame); }
        static void Until(Func<bool> condition) { for (var deadline = Environment.TickCount64 + 5000; !condition() && Environment.TickCount64 < deadline;) { Settle(); Thread.Sleep(10); } }
        var folder = Path.Combine(directory, "Films"); Directory.CreateDirectory(folder);
        var video = Path.Combine(folder, "Dune.Part.One.2021.2160p.UHD.BluRay.REMUX.HDR.HEVC.Atmos-EPSiLON.mkv"); File.WriteAllBytes(video, new byte[131072]);
        var search = new SubtitleSearch("Dune: Part One", ["en", "ru"], video, 2021, TmdbId: "438631");
        static byte[] Subtitle(string file) => Encoding.UTF8.GetBytes($"1\r\n00:00:01,000 --> 00:00:03,000\r\nDreams are messages from the deep. ({file})\r\n");
        var mode = "found";
        var api = new Api(request => request.RequestUri!.AbsolutePath switch
        {
            "/api/v1/subtitles" => mode switch
            {
                "empty" => Json(new JsonObject { ["data"] = new JsonArray() }),
                "refused" => Json(new JsonObject { ["message"] = "You cannot consume this service" }, HttpStatusCode.Forbidden),
                _ => Json(Found.DeepClone())
            },
            "/api/v1/download" => Json(new JsonObject { ["link"] = $"https://dl.opensubtitles.example/file/{JsonNode.Parse(request.Content!.ReadAsStringAsync().Result)!["file_id"]}.srt",
                ["file_name"] = "Dune.srt", ["remaining"] = 4, ["reset_time"] = "13 hours" }),
            var file when file.StartsWith("/file/") => new HttpResponseMessage(HttpStatusCode.OK) { Content = new ByteArrayContent(Subtitle(Path.GetFileNameWithoutExtension(file))) },
            _ => new HttpResponseMessage(HttpStatusCode.NotFound)
        });
        using var client = new OpenSubtitlesClient("abcDEF123", http: new HttpClient(api));

        foreach (var (width, height) in new[] { (0.0, 0.0), (1000.0, 600.0), (900.0, 480.0) })
        {
            if (width == 0) window.WindowState = WindowState.Maximized; else { window.WindowState = WindowState.Normal; window.Width = width; window.Height = height; }
            window.UpdateLayout(); Settle();
            var size = width == 0 ? "maximized" : $"{width}x{height}";
            foreach (var state in new[] { "found", "empty", "refused" })
            {
                mode = state;
                var dialog = new SubtitleSearchDialog(window, "Dune: Part One", search, () => client, Path.Combine(directory, "online"));
                dialog.Show();
                var list = (ListBox)dialog.FindName("SubtitleResults");
                var status = (TextBlock)dialog.FindName("SubtitleStatus");
                Until(() => list.HasItems || state != "found" && list.IsLoaded && !dialog.FindVisualText("Searching OpenSubtitles…"));
                // The dialog fades and grows in as it opens; it is drawn once that ends.
                for (var until = Environment.TickCount64 + 600; Environment.TickCount64 < until;) { Settle(); Thread.Sleep(15); }
                var popup = (Popup)typeof(InAppDialog).GetField("popup", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(dialog)!;
                var layer = (FrameworkElement)popup.Child; layer.UpdateLayout();
                GetWindowRect(((System.Windows.Interop.HwndSource)PresentationSource.FromVisual(layer)).Handle, out var rect);
                var download = (Button)dialog.FindName("SubtitleDownload");
                var top = download.PointToScreen(new Point(0, 0)); var corner = download.PointToScreen(new Point(download.ActualWidth, download.ActualHeight));
                check(top.Y >= rect.Top && corner.Y <= rect.Bottom && corner.X <= rect.Right, $"Download is in view with {state} results in a {size} window ({top.Y:F0}-{corner.Y:F0} px, popup {rect.Top}-{rect.Bottom})");
                var image = new RenderTargetBitmap((int)Math.Ceiling(layer.ActualWidth), (int)Math.Ceiling(layer.ActualHeight), 96, 96, PixelFormats.Pbgra32); image.Render(layer);
                var encoder = new PngBitmapEncoder(); encoder.Frames.Add(BitmapFrame.Create(image));
                using (var file = File.Create(Path.Combine(directory, $"subtitles-{state}-{size}.png"))) encoder.Save(file);
                switch (state)
                {
                    case "found":
                        var rows = list.Items.Cast<SubtitleSearchDialog.Row>().ToArray();
                        check(rows.Length == 8 && rows[0].MatchesFile && rows[0].Detail.StartsWith("Made for this file") && list.SelectedIndex == 0 && download.IsEnabled,
                            $"results list the one made for this file first and selected, ready to download ({size})");
                        check(rows.Last().Language == "Portuguese (Brazil)" && rows.Single(x => x.Release == "Dune 2021 HDRip").Detail.Contains("Machine translated"),
                            "other languages follow the user's, and machine translations say so");
                        check(status.Text == "8 found · 1 made for this file", "the status counts the results: " + status.Text);
                        break;
                    case "empty":
                        check(!list.HasItems && !download.IsEnabled && dialog.FindVisualText("No subtitles found"), $"no results says so and offers what to try ({size})");
                        break;
                    case "refused":
                        check(dialog.FindVisualText("OpenSubtitles didn't accept BlackPearl's key: You cannot consume this service."), $"a refused key is shown in the dialog ({size})");
                        break;
                }
                dialog.Close(); Settle();
            }
        }

        // Choosing a result and Download saves it beside the video, named with its language, and closes the dialog.
        mode = "found";
        var picker = new SubtitleSearchDialog(window, "Dune: Part One", search, () => client, Path.Combine(directory, "online"));
        picker.Show();
        var results = (ListBox)picker.FindName("SubtitleResults");
        Until(() => results.HasItems);
        results.SelectedItem = results.Items.Cast<SubtitleSearchDialog.Row>().Single(r => r.Subtitle.FileId == "1002"); Settle();
        ((Button)picker.FindName("SubtitleDownload")).RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
        Until(() => !picker.IsOpen);
        var saved = Path.Combine(folder, "Dune.Part.One.2021.2160p.UHD.BluRay.REMUX.HDR.HEVC.Atmos-EPSiLON.en.srt");
        check(!picker.IsOpen && picker.DialogResult == true && picker.Saved is { BesideVideo: true, Allowance: "4 OpenSubtitles downloads left today." } result && result.Path == saved &&
            File.ReadAllBytes(saved).SequenceEqual(Subtitle(((SubtitleSearchDialog.Row)results.SelectedItem).Subtitle.FileId)) && SubtitleFiles.VlcSidecars(video).Contains(saved),
            "Download saves the chosen subtitles beside the video, where VLC finds them, and closes the dialog");

        await PlayerChecks(window, directory, client, check);
    }

    // The player's Subtitles menu and the video page, on a video that really plays: Search online opens the dialog, and
    // the subtitles chosen there are switched on in VLC, or listed on the page.
    static async Task PlayerChecks(MainWindow window, string directory, OpenSubtitlesClient client, Action<bool, string> check)
    {
        const BindingFlags flags = BindingFlags.NonPublic | BindingFlags.Instance;
        T Field<T>(string name) => (T)typeof(MainWindow).GetField(name, flags)!.GetValue(window)!;
        void Set(string name, object? value) => typeof(MainWindow).GetField(name, flags)!.SetValue(window, value);
        object? Call(string name, params object?[] args) => typeof(MainWindow).GetMethods(flags).First(m => m.Name == name && m.GetParameters().Length == args.Length).Invoke(window, args);
        static void Settle() { var frame = new DispatcherFrame(); Dispatcher.CurrentDispatcher.BeginInvoke(DispatcherPriority.ContextIdle, () => frame.Continue = false); Dispatcher.PushFrame(frame); }
        // While a dialog is open its caller waits; this answers it as a person would: a result, then Download.
        // The player's language preferences follow the user's locale. Select the
        // two distinct English files by identity, independent of their ranking.
        void AnswerNextDialog(string fileId) => _ = Dispatcher.CurrentDispatcher.InvokeAsync(async () =>
        {
            for (var i = 0; i < 100 && InAppDialog.Open.Count == 0; i++) await Task.Delay(50);
            var dialog = (SubtitleSearchDialog)InAppDialog.Open[0];
            var list = (ListBox)dialog.FindName("SubtitleResults");
            for (var i = 0; i < 100 && !list.HasItems; i++) await Task.Delay(50);
            var chosen = list.Items.Cast<SubtitleSearchDialog.Row>().SingleOrDefault(r => r.Subtitle.FileId == fileId);
            if (chosen is null) { dialog.Close(); return; }
            list.SelectedItem = chosen;
            ((Button)dialog.FindName("SubtitleDownload")).RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
        });
        var folder = Path.Combine(directory, "Playing"); Directory.CreateDirectory(folder);
        var path = Path.Combine(folder, "Dune.2021.1080p.WEBRip.x264-RARBG.avi");
        VideoFixture.Write(path, 30);
        var item = new MediaItem("subtitle-search-film", path, "Dune", "Movie", Year: 2021, ProviderIds: new() { ["tmdb"] = "438631" });
        Set("subtitleClient", client);
        await (Task)Call("PlayLocalItem", item)!;
        var player = Field<LibVLCSharp.Shared.MediaPlayer>("player");
        for (var i = 0; i < 100 && !(player.IsPlaying && Field<bool>("ready")); i++) await Task.Delay(100);
        Call("UpdateSessionControls");
        var button = (Button)window.FindName("SearchSubtitlesButton");
        var menu = (Popup)window.FindName("SubtitleMenu");
        menu.IsOpen = true;
        for (var i = 0; i < 20; i++) { Settle(); await Task.Delay(25); }
        check(player.IsPlaying && button.IsEnabled && button.IsVisible, "a playing video's Subtitles menu offers Search online");
        if (menu.Child is FrameworkElement content)
        {
            var dpi = VisualTreeHelper.GetDpi(content);
            var image = new RenderTargetBitmap((int)Math.Ceiling(content.ActualWidth * dpi.DpiScaleX), (int)Math.Ceiling(content.ActualHeight * dpi.DpiScaleY), dpi.PixelsPerInchX, dpi.PixelsPerInchY, PixelFormats.Pbgra32);
            image.Render(content);
            var encoder = new PngBitmapEncoder(); encoder.Frames.Add(BitmapFrame.Create(image));
            using var file = File.Create(Path.Combine(directory, "subtitle-menu.png")); encoder.Save(file);
        }
        // Over the playing video, in the window and in fullscreen, the dialog stays above LibVLC's see-through window over the
        // video, which holds the player's controls and pauses on a click. Focusing a player control activates that window and
        // lifts it, and the closing Subtitles menu once did that; both are done here. In fullscreen the popup can't cover the
        // whole screen, and the rest of the video is dimmed in that window, where the main window can't draw.
        menu.IsOpen = false;
        for (var i = 0; i < 20; i++) { Settle(); await Task.Delay(25); }
        var overlayContent = (FrameworkElement)window.FindName("PlayerOverlay");
        var overlayWindow = Window.GetWindow(overlayContent)!;
        var overlayHandle = new System.Windows.Interop.WindowInteropHelper(overlayWindow).Handle;
        foreach (var full in new[] { false, true })
        {
            var mode = full ? "in fullscreen" : "in the window";
            if (full) { Call("SetFullscreen", true); for (var i = 0; i < 20; i++) { Settle(); await Task.Delay(25); } }
            var problems = new List<string>();
            var opened = false;
            var probe = Dispatcher.CurrentDispatcher.InvokeAsync(async () =>
            {
                for (var i = 0; i < 100 && !InAppDialog.Open.OfType<SubtitleSearchDialog>().Any(); i++) await Task.Delay(50);
                if (InAppDialog.Open.OfType<SubtitleSearchDialog>().FirstOrDefault() is not { } dialog) return;
                opened = true;
                var list = (ListBox)dialog.FindName("SubtitleResults");
                for (var i = 0; i < 100 && !list.HasItems; i++) await Task.Delay(50);
                var popup = (Popup)typeof(InAppDialog).GetField("popup", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(dialog)!;
                var dialogHandle = ((System.Windows.Interop.HwndSource)PresentationSource.FromVisual(popup.Child)!).Handle;
                void Look(string when)
                {
                    if (!Above(dialogHandle, overlayHandle)) problems.Add($"the video's window is above the dialog {when}");
                    foreach (var name in new[] { "SubtitleQuery", "SubtitleSearchButton", "SubtitleDownload", "SubtitleResults" })
                    {
                        var control = (FrameworkElement)dialog.FindName(name);
                        var centre = control.PointToScreen(new Point(control.ActualWidth / 2, control.ActualHeight / 2));
                        var hit = GetAncestor(WindowFromPoint(new NativePoint { X = (int)centre.X, Y = (int)centre.Y }), 2);
                        if (hit != dialogHandle) problems.Add($"{when}, {name} is under {ClassName(hit)}");
                    }
                    if (!dialog.IsKeyboardFocusWithin) problems.Add($"{when}, keyboard focus is on {Keyboard.FocusedElement?.GetType().Name ?? "nothing"}");
                }
                // Past the menu's fold and the player's next tick.
                for (var i = 0; i < 32; i++) { Settle(); await Task.Delay(25); }
                Look("once open");
                // What a player control taking focus does to the video's window, and anything else that activates or raises it.
                var mainHandle = new System.Windows.Interop.WindowInteropHelper(window).Handle;
                SetActiveWindow(mainHandle);
                overlayContent.Focus();
                for (var i = 0; i < 12; i++) { Settle(); await Task.Delay(25); }
                Look("after the player takes focus");
                SetActiveWindow(mainHandle);
                SetActiveWindow(overlayHandle);
                for (var i = 0; i < 12; i++) { Settle(); await Task.Delay(25); }
                Look("after the video's window is activated");
                SetWindowPos(overlayHandle, IntPtr.Zero, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010);
                for (var i = 0; i < 12; i++) { Settle(); await Task.Delay(25); }
                Look("after the video's window is raised");
                if (full)
                {
                    // The popup is narrower than the screen; the video beside it is dimmed as much as the video behind it.
                    var root = (Visual)VisualTreeHelper.GetChild(overlayWindow, 0);
                    var dpi = VisualTreeHelper.GetDpi(overlayWindow);
                    var image = new RenderTargetBitmap((int)Math.Ceiling(overlayWindow.ActualWidth * dpi.DpiScaleX), (int)Math.Ceiling(overlayWindow.ActualHeight * dpi.DpiScaleY), dpi.PixelsPerInchX, dpi.PixelsPerInchY, PixelFormats.Pbgra32);
                    image.Render(root);
                    var edge = popup.Child.PointToScreen(new Point());
                    var margin = overlayContent.PointFromScreen(edge);
                    byte Alpha(double x, double y)
                    {
                        var pixel = new byte[4];
                        image.CopyPixels(new Int32Rect((int)(x * dpi.DpiScaleX), (int)(y * dpi.DpiScaleY), 1, 1), pixel, 4, 0);
                        return pixel[3];
                    }
                    var scrim = ((SolidColorBrush)popup.Child.GetValue(Panel.BackgroundProperty)).Color.A;
                    var middle = overlayContent.ActualHeight / 2;
                    if (margin.X < 8) problems.Add($"the popup fills the screen ({margin.X:0} DIP margin), so no margin is checked");
                    else if (Alpha(margin.X / 2, middle) < scrim - 2 || Alpha(overlayContent.ActualWidth - margin.X / 2, middle) < scrim - 2)
                        problems.Add($"the video beside the popup is not dimmed (alpha {Alpha(margin.X / 2, middle)} and {Alpha(overlayContent.ActualWidth - margin.X / 2, middle)}, scrim {scrim})");
                    else if (Alpha(overlayContent.ActualWidth / 2, middle) > 8)
                        problems.Add($"the video's window dims the video under the popup as well (alpha {Alpha(overlayContent.ActualWidth / 2, middle)})");
                    var encoder = new PngBitmapEncoder(); encoder.Frames.Add(BitmapFrame.Create(image));
                    using (var file = File.Create(Path.Combine(directory, "subtitle-dialog-fullscreen-overlay.png"))) encoder.Save(file);
                    // The dialog's popup too, with where it sits over the video's window, to see the two together.
                    var card = (FrameworkElement)popup.Child;
                    var cardImage = new RenderTargetBitmap((int)Math.Ceiling(card.ActualWidth * dpi.DpiScaleX), (int)Math.Ceiling(card.ActualHeight * dpi.DpiScaleY), dpi.PixelsPerInchX, dpi.PixelsPerInchY, PixelFormats.Pbgra32);
                    cardImage.Render(card);
                    var cardEncoder = new PngBitmapEncoder(); cardEncoder.Frames.Add(BitmapFrame.Create(cardImage));
                    using (var file = File.Create(Path.Combine(directory, "subtitle-dialog-fullscreen-popup.png"))) cardEncoder.Save(file);
                    File.WriteAllText(Path.Combine(directory, "subtitle-dialog-fullscreen-popup.txt"), $"{margin.X * dpi.DpiScaleX:0} {margin.Y * dpi.DpiScaleY:0}");
                }
                dialog.Close();
            });
            menu.IsOpen = true;
            for (var i = 0; i < 20; i++) { Settle(); await Task.Delay(25); }
            // A click on Search online leaves keyboard focus on it while its menu folds away.
            button.Focus();
            button.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
            await probe.Task.Unwrap();
            check(opened && problems.Count == 0, $"{mode}, the Subtitles online dialog stays above the player's controls and keeps the keyboard{(problems.Count == 0 ? "" : ": " + string.Join("; ", problems))}");
            for (var i = 0; i < 4; i++) { Settle(); await Task.Delay(25); }
            check(overlayContent.IsKeyboardFocused, $"{mode}, closing the dialog gives the keys back to the player (focus on {Keyboard.FocusedElement?.GetType().Name ?? "nothing"})");
            if (full) { Call("SetFullscreen", false); for (var i = 0; i < 20; i++) { Settle(); await Task.Delay(25); } }
        }

        // Load file opens Windows' own file picker, which only disables the main window: the video's window stays
        // clickable beside it, and a click there, or the folding menu handing focus to the player, lifted that window
        // over the picker. The picker stays on top, the video's window waits, and the keys come back after.
        var mainHandle = new System.Windows.Interop.WindowInteropHelper(window).Handle;
        foreach (var full in new[] { false, true })
        {
            var mode = full ? "in fullscreen" : "in the window";
            if (full) { Call("SetFullscreen", true); for (var i = 0; i < 20; i++) { Settle(); await Task.Delay(25); } }
            var problems = new List<string>();
            var found = IntPtr.Zero;
            var probe = Dispatcher.CurrentDispatcher.InvokeAsync(async () =>
            {
                for (var i = 0; i < 100 && (found = OwnedDialog(mainHandle)) == IntPtr.Zero; i++) await Task.Delay(50);
                if (found == IntPtr.Zero) return;
                // Past the menu's fold.
                for (var i = 0; i < 16; i++) await Task.Delay(25);
                if (!Above(found, overlayHandle)) problems.Add("the video's window is above the file picker once open");
                // A click activates a window that takes clicks; a disabled one, as the window is under a Windows dialog, ignores it.
                if (IsWindowEnabled(overlayHandle))
                {
                    problems.Add("the video's window takes clicks beside the file picker");
                    SetActiveWindow(overlayHandle);
                    for (var i = 0; i < 8; i++) await Task.Delay(25);
                    if (!Above(found, overlayHandle)) problems.Add("the video's window is above the file picker after a click on it");
                }
                PostMessage(found, 0x0010 /* WM_CLOSE */, IntPtr.Zero, IntPtr.Zero);
            });
            var loadButton = (Button)window.FindName("LoadSubtitlesButton");
            menu.IsOpen = true;
            for (var i = 0; i < 20; i++) { Settle(); await Task.Delay(25); }
            loadButton.Focus();
            loadButton.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
            await probe.Task.Unwrap();
            for (var i = 0; i < 16; i++) { Settle(); await Task.Delay(25); }
            check(found != IntPtr.Zero && problems.Count == 0, $"{mode}, the file picker from Load file stays above the player's controls{(problems.Count == 0 ? "" : ": " + string.Join("; ", problems))}");
            check(IsWindowEnabled(overlayHandle) && overlayContent.IsKeyboardFocused && !menu.IsOpen,
                $"{mode}, closing the file picker gives the player its clicks and keys back (focus on {Keyboard.FocusedElement?.GetType().Name ?? "nothing"})");
            if (full) { Call("SetFullscreen", false); for (var i = 0; i < 20; i++) { Settle(); await Task.Delay(25); } }
        }

        // Notices in the corner, such as auto-download's, also show while the player is open. A click on the video activates
        // its window, which once covered them, so their close button paused the video instead.
        {
            const string text = "Fargo S01E10 is ready to watch.";
            var dismiss = InAppDialog.Toast(window, text, TimeSpan.FromSeconds(20));
            for (var i = 0; i < 12; i++) { Settle(); await Task.Delay(25); }
            var toast = System.Windows.PresentationSource.CurrentSources.OfType<System.Windows.Interop.HwndSource>()
                .FirstOrDefault(source => source.RootVisual is { } root && HasText(root, text))?.Handle ?? IntPtr.Zero;
            var problems = new List<string>();
            if (toast == IntPtr.Zero) problems.Add("no notice");
            else
            {
                if (!Above(toast, overlayHandle)) problems.Add("below the video's window once shown");
                SetActiveWindow(mainHandle); overlayContent.Focus();
                for (var i = 0; i < 12; i++) { Settle(); await Task.Delay(25); }
                if (!Above(toast, overlayHandle)) problems.Add("below the video's window after a click on the video");
                SetWindowPos(overlayHandle, IntPtr.Zero, 0, 0, 0, 0, 0x0001 | 0x0002 | 0x0010);
                for (var i = 0; i < 12; i++) { Settle(); await Task.Delay(25); }
                if (!Above(toast, overlayHandle)) problems.Add("below the video's window after it is raised");
            }
            dismiss();
            check(problems.Count == 0, $"a notice over the player stays above its controls{(problems.Count == 0 ? "" : ": " + string.Join("; ", problems))}");
        }

        var before = player.SpuDescription.Select(track => track.Id).ToHashSet();
        menu.IsOpen = true;
        for (var i = 0; i < 10; i++) { Settle(); await Task.Delay(25); }
        AnswerNextDialog("1002");
        button.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
        var saved = Path.Combine(folder, "Dune.2021.1080p.WEBRip.x264-RARBG.en.srt");
        for (var i = 0; i < 60 && !player.SpuDescription.Any(track => !before.Contains(track.Id) && player.Spu == track.Id); i++) await Task.Delay(100);
        // The menu folds away for a moment after Search online closes it.
        for (var i = 0; i < 40 && menu.IsOpen; i++) await Task.Delay(50);
        var status = ((TextBlock)window.FindName("StatusText"))?.Text ?? "";
        check(!menu.IsOpen && File.Exists(saved) && player.SpuDescription.Any(track => !before.Contains(track.Id) && player.Spu == track.Id),
            $"Search online saves the chosen subtitles beside the video and switches them on in the player (track {player.Spu} of {string.Join(", ", player.SpuDescription.Select(track => $"{track.Id} {track.Name}"))}, menu open {menu.IsOpen}, saved {File.Exists(saved)}, dialogs {InAppDialog.Open.Count}, status “{status}”)");

        // The video page: Find online saves another file beside the video, and the page lists it.
        Set("selected", item);
        ((TextBox)window.FindName("DetailFile")).Text = path;
        Call("ShowDetailTracks", item);
        var tracks = (FrameworkElement)window.FindName("DetailTracks");
        for (var i = 0; i < 100 && tracks.Visibility != Visibility.Visible; i++) await Task.Delay(50);
        var listed = (System.Windows.Documents.Run)window.FindName("DetailSubtitles");
        var link = (System.Windows.Documents.Hyperlink)window.FindName("DetailFindSubtitles");
        var firstListing = listed.Text;
        AnswerNextDialog("1003");
        link.RaiseEvent(new RoutedEventArgs(System.Windows.Documents.Hyperlink.ClickEvent));
        for (var i = 0; i < 100 && listed.Text == firstListing; i++) await Task.Delay(50);
        check(firstListing == "English (file)" && listed.Text == "English (file), English (file)" && tracks.Visibility == Visibility.Visible,
            $"the video page offers Find online, and lists the subtitles it saved: “{firstListing}” then “{listed.Text}”");
        player.Stop();
    }

    // Whether any text in the dialog shows this, so states are checked as drawn rather than by field.
    static bool FindVisualText(this InAppDialog dialog, string text)
    {
        var popup = (Popup)typeof(InAppDialog).GetField("popup", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(dialog)!;
        bool Walk(DependencyObject node)
        {
            if (node is TextBlock { IsVisible: true } block && block.Text == text) return true;
            for (var i = 0; i < VisualTreeHelper.GetChildrenCount(node); i++) if (Walk(VisualTreeHelper.GetChild(node, i))) return true;
            return false;
        }
        return popup.Child is { } child && Walk(child);
    }
}
