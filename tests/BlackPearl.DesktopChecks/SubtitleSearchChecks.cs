using System.IO;
using System.Net;
using System.Net.Http;
using System.Reflection;
using System.Text;
using System.Text.Json.Nodes;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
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
        results.SelectedIndex = 1; Settle();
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
        void AnswerNextDialog(int row) => _ = Dispatcher.CurrentDispatcher.InvokeAsync(async () =>
        {
            for (var i = 0; i < 100 && InAppDialog.Open.Count == 0; i++) await Task.Delay(50);
            var dialog = (SubtitleSearchDialog)InAppDialog.Open[0];
            var list = (ListBox)dialog.FindName("SubtitleResults");
            for (var i = 0; i < 100 && !list.HasItems; i++) await Task.Delay(50);
            list.SelectedIndex = row;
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
        var before = player.SpuDescription.Select(track => track.Id).ToHashSet();
        AnswerNextDialog(1);
        button.RaiseEvent(new RoutedEventArgs(ButtonBase.ClickEvent));
        var saved = Path.Combine(folder, "Dune.2021.1080p.WEBRip.x264-RARBG.en.srt");
        for (var i = 0; i < 60 && !player.SpuDescription.Any(track => !before.Contains(track.Id) && player.Spu == track.Id); i++) await Task.Delay(100);
        var status = ((TextBlock)window.FindName("StatusText"))?.Text ?? "";
        check(!menu.IsOpen && File.Exists(saved) && player.SpuDescription.Any(track => !before.Contains(track.Id) && player.Spu == track.Id),
            $"Search online saves the chosen subtitles beside the video and switches them on in the player (track {player.Spu})");

        // The video page: Find online saves another file beside the video, and the page lists it.
        Set("selected", item);
        ((TextBox)window.FindName("DetailFile")).Text = path;
        Call("ShowDetailTracks", item);
        var tracks = (FrameworkElement)window.FindName("DetailTracks");
        for (var i = 0; i < 100 && tracks.Visibility != Visibility.Visible; i++) await Task.Delay(50);
        var listed = (System.Windows.Documents.Run)window.FindName("DetailSubtitles");
        var link = (System.Windows.Documents.Hyperlink)window.FindName("DetailFindSubtitles");
        var firstListing = listed.Text;
        AnswerNextDialog(2);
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
