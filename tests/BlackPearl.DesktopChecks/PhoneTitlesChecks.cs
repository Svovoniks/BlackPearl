using System.Diagnostics;
using System.IO;
using System.Text.Json;
using BlackPearl.Core;
using BlackPearl.Desktop;

// What BlackPearl Mobile does with titles the PC doesn't have yet (PhoneTitles.cs): missing and upcoming episodes in its
// lists, Acquire step by step with a plugin, and Add titles. Through a local room server with a stand-in phone, a
// stand-in plugin and a stand-in metadata provider, so nothing is downloaded or looked up.
static class PhoneTitlesChecks
{
    static int passed;
    static void Check(bool condition, string name)
    {
        if (!condition) throw new Exception("FAIL: " + name);
        Console.WriteLine("PASS: " + name); passed++;
    }

    public static async Task Run(string directory)
    {
        using var listener = new System.Net.Sockets.TcpListener(System.Net.IPAddress.Loopback, 0); listener.Start();
        var url = "http://localhost:" + ((System.Net.IPEndPoint)listener.LocalEndpoint).Port; listener.Stop();
        var sdk = File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : Environment.GetEnvironmentVariable("DOTNET_HOST_PATH") ?? "dotnet";
        var start = new ProcessStartInfo(sdk) { UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
        start.ArgumentList.Add(Path.GetFullPath("src/BlackPearl.Server/bin/Release/net10.0/BlackPearl.Server.dll"));
        start.ArgumentList.Add("--urls"); start.ArgumentList.Add(url); start.Environment["BLACKPEARL_DATA"] = Path.Combine(directory, "titles-server");
        using var server = Process.Start(start)!; server.BeginOutputReadLine(); server.BeginErrorReadLine();
        try
        {
            using (var http = new System.Net.Http.HttpClient())
                for (var attempt = 0; ; attempt++)
                {
                    try { using var response = await http.GetAsync(url + "/health"); if (response.IsSuccessStatusCode) break; } catch (System.Net.Http.HttpRequestException) { }
                    if (attempt >= 200) throw new IOException("Phone titles check server did not start"); await Task.Delay(50);
                }

            var data = Path.Combine(directory, "phone-titles");
            Directory.CreateDirectory(data);
            var shows = Path.Combine(data, "Shows"); Directory.CreateDirectory(shows);
            var store = new LibraryStore(data);
            // A show with two episodes on disk, one missing and one upcoming; a show the PC only knows from placeholders
            // (its files went), which the PC's own lists leave out; and a film added before its file.
            var items = new List<MediaItem>();
            foreach (var episode in new[] { 1, 2 })
            {
                var file = Path.Combine(shows, "Harbor Lights", $"Harbor Lights S01E0{episode}.mkv");
                Directory.CreateDirectory(Path.GetDirectoryName(file)!); File.WriteAllBytes(file, new byte[1000]);
                items.Add(new MediaItem($"harbor-{episode}", file, "Harbor Lights", "Show", 2023, "Harbor Lights", 1, episode, SeriesPath: Path.GetDirectoryName(file)));
            }
            items.Add(new MediaItem("harbor-3", Path.Combine(data, ".missing", "harbor-3"), "Harbor Lights", "Show", 2023, "Harbor Lights", 1, 3, Available: false, IsVirtual: true,
                AirDate: "2024-01-05", EpisodeTitle: "Dead Air"));
            items.Add(new MediaItem("harbor-4", Path.Combine(data, ".missing", "harbor-4"), "Harbor Lights", "Show", 2023, "Harbor Lights", 1, 4, Available: false, IsVirtual: true,
                AirDate: "2099-01-05"));
            items.Add(new MediaItem("ghost-1", Path.Combine(data, ".missing", "ghost-1"), "Ghost Show", "Show", 2020, "Ghost Show", 1, 1, Available: false, IsVirtual: true, AirDate: "2021-01-01"));
            var filmKey = WantedTitles.Key("tmdb", "movie", 77);
            items.Add(new MediaItem(filmKey, Path.Combine(data, ".missing", filmKey), "The Long Quiet", "Movie", 2024, Available: false, IsVirtual: true, AirDate: "2024-03-01"));
            store.SaveWanted(new WantedTitle(filmKey, "tmdb", 77, "movie", "Movie", "The Long Quiet", 2024, [], false, Wire.Now));
            var folders = new List<LibraryFolder> { new(shows, "Show"), new(Path.Combine(data, "Films"), "Movie") };

            var paired = new PairedPhone(PhoneRemoteProtocol.NewHex(16), "Check phone", PhoneRemoteProtocol.NewHex(32), Wire.Now, Wire.Now);
            new LibraryPhoneStore(store).Save([paired]);
            using var remote = new PhoneRemoteHost(new PhoneRemoteOptions
            {
                Server = url, HostKey = PersistentRooms.NewKey(), PcName = "Check PC", AppVersion = "0.0.0-check", Store = new LibraryPhoneStore(store),
                Features = [.. PhoneLibrary.Features, .. PhoneTitles.Features],
            });
            var dispatcher = System.Windows.Threading.Dispatcher.CurrentDispatcher;
            void Post(Action action) => dispatcher.BeginInvoke(action);
            var library = new PhoneLibrary(store, () => remote, Post, CancellationToken.None)
            {
                Items = () => items, WasWatched = _ => false, SetWatched = (_, _) => { }, MarkWatched = (_, _, _, _) => { }, Play = (_, _) => Task.FromResult(true),
            };
            // The stand-in plugin lists two provider titles, then the releases of the one picked.
            var plugin = new AcquisitionPlugin("check", "Check provider", "Lists releases", ["show", "movie"], "check.ps1", [], data, 60, Interactive: true);
            var browsed = new List<AcquisitionRequest>(); var acquired = new List<AcquisitionRequest>();
            // Releases named by magnet links of a few kilobytes, as some plugins name them: a season of them still lists whole.
            var longIds = false;
            AcquisitionResult Releases(AcquisitionRequest request) => request.Action == "search"
                ? new(true, "2 titles", "shows", [new("show-2", "Harbor Lights Again", "2019"), new("show-1", "Harbor Lights", "2023")])
                : longIds ? new(true, "80 releases", "releases", Enumerable.Range(1, 80).Select(n => new AcquisitionChoice("magnet:?xt=urn:btih:" + n + new string('x', 3000),
                    $"[Group] Harbor Lights - {n:00} (1080p).mkv", "1080p", n == 3, n == 3 ? "S01E03" : null, 1080)).ToArray())
                : new(true, "3 releases", "releases", [
                    new("e3-720", "[Group] Harbor Lights - 03 (720p).mkv", "720p", false, "S01E03", 720),
                    new("e3-1080", "[Group] Harbor Lights - 03 (1080p).mkv", "1080p", true, "S01E03", 1080),
                    new("pack", "[Group] Harbor Lights - Season 1 (1080p)", "Batch", false, null, 1080, Assignable: true)]);
            // The stand-in provider: a show already in the library, a new show, a film, and a show from a source without episode lists.
            var harbor = new MetadataMatch(501, "tv", "Harbor Lights", "2023", "/harbor.jpg", "A ferry crew.", Provider: "tmdb");
            var fog = new MetadataMatch(600, "tv", "Fog Coast", "2025", "/fog.jpg", "A coast in fog.", Provider: "tmdb");
            var film = new MetadataMatch(700, "movie", "Harbor Lights", "1998", null, "A film.", Provider: "wikipedia");
            var wiki = new MetadataMatch(800, "tv", "Harbor Lights (radio)", "1950", null, "Radio.", Provider: "wikipedia");
            AddTitleChoice? addedChoice = null;
            var poster = Path.Combine(data, "poster.png");
            var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder();
            encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(System.Windows.Media.Imaging.BitmapSource.Create(4, 6, 96, 96,
                System.Windows.Media.PixelFormats.Bgr32, null, new byte[4 * 6 * 4], 4 * 4)));
            using (var file = File.Create(poster)) encoder.Save(file);
            var titles = new PhoneTitles(store, library, () => remote, Post, CancellationToken.None)
            {
                Items = () => items, Folders = () => folders, Plugins = () => [plugin],
                Browse = (_, request, _) => { browsed.Add(request); return Task.FromResult(Releases(request)); },
                Acquire = (_, request) => { acquired.Add(request); return Task.FromResult(new AcquisitionResult(true, "Sent Harbor Lights S01 to the downloader")); },
                Search = (_, _) => Task.FromResult(new MetadataSearchResult([harbor, fog, film, wiki], [])),
                Details = (match, _) => Task.FromResult<(MetadataMatch, MetadataSeason[])>((match, match.Id == 600
                    ? [new(1, null, null, null, "2025-01-01", [new(1, "One", null, null, "2025-01-01", 40), new(2, "Two", null, null, "2025-01-08", 40)]),
                       new(2, null, null, null, null, [new(1, "Later", null, null, "2099-01-01", 40)])]
                    : [])),
                Poster = (match, _) => Task.FromResult<string?>(match.Poster is null ? null : poster),
                Add = choice =>
                {
                    addedChoice = choice;
                    var key = WantedTitles.Key(choice.Match!.Provider, choice.Match.Type, choice.Match.Id);
                    var placeholder = new MediaItem(key + "-s1e1", Path.Combine(data, ".missing", key), "Fog Coast", "Show", 2025, "Fog Coast", 1, 1, Available: false, IsVirtual: true,
                        AirDate: "2025-01-01", ShowId: key);
                    items.Add(placeholder);
                    store.SaveWanted(new WantedTitle(key, "tmdb", 600, "tv", choice.Kind, "Fog Coast", 2025, choice.Tracked ?? [], choice.AddNewSeasons, Wire.Now));
                    return Task.FromResult<MediaItem?>(placeholder);
                },
            };
            library.Attach(remote); titles.Attach(remote);
            remote.CurrentState = () => new RemoteState(false);
            remote.Start();
            for (var waited = 0; !remote.ServerReady && waited < 15000; waited += 50) await Task.Delay(50);
            Check(remote.ServerReady, "the PC connects to the local room server for phones");
            await using var phone = await FakePhone.Connect(url, remote.PcId, paired.Id, paired.Secret);
            Check(await phone.Opened() && await phone.MediaOpened(), "the stand-in phone links to the PC");
            phone.Send(new { type = "hello", protocol = 1, app = "check", device = "Check phone" });
            var welcome = await phone.Next("welcome", 10000);
            var features = welcome?.GetProperty("features").EnumerateArray().Select(x => x.GetString()).ToArray() ?? [];
            Check(new[] { "missing", "acquire", "add-title" }.All(features.Contains), "the PC offers missing episodes, Acquire and Add titles");

            long request = 100;
            async Task<JsonElement[]> Page(object browse)
            {
                var fields = JsonSerializer.SerializeToElement(browse, Wire.Json).EnumerateObject().ToDictionary(x => x.Name, x => (object)x.Value);
                fields["type"] = "browse"; fields["request"] = ++request;
                phone.Send(fields);
                return (await phone.Next("page", 10000))?.GetProperty("entries").EnumerateArray().ToArray() ?? [];
            }
            static string[] Ids(JsonElement[] entries) => entries.Select(x => x.GetProperty("id").GetString()!).ToArray();

            // Missing and upcoming in the lists, only when asked for.
            var season = await Page(new { parentId = "harbor-1", season = 1 });
            Check(Ids(season).SequenceEqual(["harbor-1", "harbor-2"]), "a phone that doesn't ask for placeholders lists only files, as before");
            season = await Page(new { parentId = "harbor-1", season = 1, missing = true });
            Check(Ids(season).SequenceEqual(["harbor-1", "harbor-2", "harbor-3", "harbor-4"]), "with missing, a season lists its missing and upcoming episodes in order");
            Check(season[2].GetProperty("placeholder").GetBoolean() && !season[2].GetProperty("playable").GetBoolean() && season[2].GetProperty("airDate").GetString() == "2024-01-05"
                && !season[0].GetProperty("placeholder").GetBoolean() && season[0].GetProperty("playable").GetBoolean(), "a missing episode is marked as a placeholder, with its air date, and isn't playable");
            var all = await Page(new { category = 0, missing = true });
            Check(Ids(all).Contains(filmKey) && all.First(x => x.GetProperty("id").GetString() == filmKey).GetProperty("placeholder").GetBoolean(),
                "a film added before its file lists, as a placeholder");
            Check(!Ids(all).Contains("ghost-1") && !Ids(await Page(new { category = 0 })).Contains(filmKey),
                "a show with only placeholders and no wanted title stays out, as on the PC; without missing, the wanted film does too");

            // Acquire: the season's options, the plugin's titles, its releases, and the download.
            phone.Send(new { type = "acquire-options", request = ++request, id = "harbor-2", level = "season", season = 1 });
            var options = await phone.Next("acquire-options", 10000);
            Check(options?.GetProperty("name").GetString() == "Harbor Lights S01" && options?.GetProperty("episodes").GetArrayLength() == 2 &&
                options?.GetProperty("plugin").GetString() == "check" && options?.GetProperty("plugins")[0].GetProperty("options").GetProperty("query").GetString() == "Harbor Lights",
                "Acquire on a season names its missing and upcoming episodes, the plugin, and the options it starts from");
            phone.Send(new { type = "acquire-options", request = ++request, id = "harbor-1", level = "episode" });
            var refused = await phone.Next("error", 10000);
            Check(refused?.GetProperty("code").GetString() == "nothing-to-acquire" && refused?.GetProperty("request").GetInt64() == request, "an episode that's on the PC has nothing to acquire");

            var target = new { id = "harbor-2", level = "season", season = 1, plugin = "check" };
            phone.Send(new { type = "acquire-browse", request = ++request, target.id, target.level, target.season, target.plugin, action = "search",
                options = new { query = "Harbor Lights", sourceUrl = "stale", resolution = 1080, filter = "" } });
            var found = await phone.Next("acquire-results", 10000);
            Check(found?.GetProperty("stage").GetString() == "shows" && found?.GetProperty("best").GetString() == "show-1" && browsed[^1].Options?.SourceUrl is null &&
                browsed[^1].Scope == "season" && browsed[^1].Episodes.Length == 2, "a search lists the provider's titles and names the one that is this show, as the PC's picker would pick it");
            phone.Send(new { type = "acquire-browse", request = ++request, target.id, target.level, target.season, target.plugin, action = "releases",
                options = new { query = "Harbor Lights", sourceUrl = "show-1", resolution = 1080, filter = "" } });
            var releases = await phone.Next("acquire-results", 10000);
            var listed = releases?.GetProperty("choices").EnumerateArray().Select(x => x.GetProperty("id").GetString()).ToArray() ?? [];
            var picked = releases?.GetProperty("picks").EnumerateArray().Select(x => x.GetString()!).ToArray() ?? [];
            Check(releases?.GetProperty("stage").GetString() == "releases" && releases?.GetProperty("choices")[0].GetProperty("title").GetString()!.Contains("(1080p)") == true &&
                picked.SequenceEqual([listed[0]]) && releases?.GetProperty("choices")[0].GetProperty("code").GetString() == "S01E03",
                "releases come ranked, with the best of each episode picked, as the PC's Select best matches");
            phone.Send(new { type = "acquire-browse", request = ++request, target.id, target.level, target.season, target.plugin, action = "releases",
                options = new { query = "Harbor Lights", resolution = 999 } });
            Check((await phone.Next("error", 10000))?.GetProperty("code").GetString() == "options", "options the PC's picker couldn't have are refused");
            phone.Send(new { type = "acquire-start", request = ++request, target.id, target.level, target.season, target.plugin, selected = Array.Empty<string>(),
                options = new { query = "Harbor Lights", sourceUrl = "show-1", resolution = 1080, filter = "" } });
            Check((await phone.Next("error", 10000))?.GetProperty("code").GetString() == "nothing-selected" && acquired.Count == 0, "nothing downloads without a ticked release");
            phone.Send(new { type = "acquire-start", request = ++request, target.id, target.level, target.season, target.plugin, selected = new[] { "e3-1080" },
                options = new { query = "Harbor Lights", sourceUrl = "show-1", resolution = 1080, filter = "" } });
            Check((await phone.Next("error", 10000))?.GetProperty("code").GetString() == "stale" && acquired.Count == 0, "a release id the phone wasn't given downloads nothing");
            phone.Send(new { type = "acquire-start", request = ++request, target.id, target.level, target.season, target.plugin, selected = picked, remember = true,
                options = new { query = "Harbor Lights", sourceUrl = "show-1", resolution = 1080, filter = "" } });
            var done = await phone.Next("acquire-done", 10000);
            var sent = acquired.LastOrDefault();
            Check(done?.GetProperty("success").GetBoolean() == true && acquired.Count == 1 && sent is { Action: "acquire", SelectedReleases: ["e3-1080"] } && sent.Options?.SourceUrl == "show-1"
                && sent.TargetDirectory.StartsWith(shows, StringComparison.OrdinalIgnoreCase), "Download asks the plugin for exactly the ticked releases, into the show's folder on the PC");
            Check(sent is not null && store.Setting(ContentAcquisition.ProviderKey(sent)) == "check" && store.Setting(ContentAcquisition.PreferenceKey("check", sent))?.Contains("show-1") == true,
                "Remember saves the plugin and its options for the season, as the PC's picker does");
            longIds = true;
            phone.Send(new { type = "acquire-browse", request = ++request, target.id, target.level, target.season, target.plugin, action = "releases",
                options = new { query = "Harbor Lights", sourceUrl = "show-1", resolution = 1080, filter = "" } });
            var many = await phone.Next("acquire-results", 10000);
            Check(many?.GetProperty("choices").GetArrayLength() == 80 && many?.GetProperty("total").GetInt32() == 80,
                "a season of releases named by long magnet links lists whole: the phone gets short ids for them");
            phone.Send(new { type = "acquire-start", request = ++request, target.id, target.level, target.season, target.plugin,
                selected = many?.GetProperty("picks").EnumerateArray().Select(x => x.GetString()).ToArray(),
                options = new { query = "Harbor Lights", sourceUrl = "show-1", resolution = 1080, filter = "" } });
            await phone.Next("acquire-done", 10000);
            Check(acquired.Count == 2 && acquired[^1].SelectedReleases is [{ Length: > 3000 } magnet] && magnet.StartsWith("magnet:?xt=urn:btih:3x"),
                "Download hands the plugin its own long id for the release ticked");
            phone.Send(new { type = "acquire-start", request = ++request, id = filmKey, level = "movie", plugin = "check",
                selected = many?.GetProperty("picks").EnumerateArray().Select(x => x.GetString()).ToArray(),
                options = new { query = "The Long Quiet", resolution = 1080, filter = "" } });
            Check((await phone.Next("error", 10000))?.GetProperty("code").GetString() == "stale" && acquired.Count == 2,
                "release ids listed for one title download nothing for another");
            phone.Send(new { type = "acquire-options", request = ++request, id = filmKey, level = "movie" });
            options = await phone.Next("acquire-options", 10000);
            Check(options?.GetProperty("scope").GetString() == "movie" && options?.GetProperty("name").GetString() == "The Long Quiet (2024)", "a film added without its file can be acquired");

            // Add titles: results with what's already here, a show's seasons, and adding it.
            phone.Send(new { type = "title-search", request = ++request, query = "harbor" });
            var results = (await phone.Next("title-results", 10000))?.GetProperty("results").EnumerateArray().ToArray() ?? [];
            Check(results.Length == 3 && results.All(x => x.GetProperty("title").GetString() != "Harbor Lights (radio)"),
                "Add titles lists films from any provider and shows only from those with episode lists, as the PC's Add title");
            Check(results[0].GetProperty("existing").ValueKind == JsonValueKind.Object && results[0].GetProperty("existing").GetProperty("level").GetString() == "series" &&
                results[1].GetProperty("existing").ValueKind == JsonValueKind.Null, "a show the library has already is marked with its entry, to open instead");
            var fogKey = results[1].GetProperty("key").GetString();
            var art = await phone.Read("art/" + results[1].GetProperty("poster").GetString() + "/200", 0, 100000);
            Check(art.Error is null && art.Bytes.Length > 0 && results[2].GetProperty("poster").ValueKind == JsonValueKind.Null, "a result's poster reads like the library's pictures");
            phone.Send(new { type = "title-details", request = ++request, key = fogKey });
            var details = await phone.Next("title-details", 10000);
            var seasons = details?.GetProperty("seasons").EnumerateArray().Select(x => (x.GetProperty("number").GetInt32(), x.GetProperty("episodes").GetInt32(), x.GetProperty("aired").GetInt32())).ToArray() ?? [];
            Check(details?.GetProperty("kind").GetString() == "Show" && seasons.SequenceEqual([(1, 2, 2), (2, 1, 0)]), "a show's details list its seasons with their aired episodes");
            phone.Send(new { type = "title-add", request = ++request, key = fogKey, kind = "Show", seasons = Array.Empty<int>() });
            Check((await phone.Next("error", 10000))?.GetProperty("code").GetString() == "no-seasons" && addedChoice is null, "a show needs a season to track");
            phone.Send(new { type = "title-add", request = ++request, key = fogKey, kind = "Anime", seasons = new[] { 1, 9 }, addNewSeasons = false, watchedThrough = 1 });
            var added = await phone.Next("title-added", 10000);
            Check(addedChoice is { Kind: "Anime", Tracked: [1], AddNewSeasons: false, WatchedThrough: 1, Poster: not null } && added?.GetProperty("entry").GetProperty("level").GetString() == "series"
                && added?.GetProperty("entry").GetProperty("placeholder").GetBoolean() == true, "Add to library adds the show with what the phone chose, and answers the entry to open");
            phone.Send(new { type = "title-add", request = ++request, key = "tmdb:tv:12345" });
            Check((await phone.Next("error", 10000))?.GetProperty("code").GetString() == "gone", "a title the phone wasn't shown has to be searched again");
            Console.WriteLine($"Phone titles checks passed: {passed}");
        }
        finally
        {
            try { server.Kill(entireProcessTree: true); } catch (InvalidOperationException) { }
        }
    }
}
