using System.Collections.Concurrent;
using System.Net;
using System.Net.Http.Headers;
using System.Security.Cryptography;
using BlackPearl.Core;
using LibVLCSharp.Shared;
using System.Diagnostics;
if (args.FirstOrDefault() == "--tv-updates")
{
    static void Test(bool ok, string note) { if (!ok) throw new Exception(note); Console.WriteLine("PASS " + note); }
    await TvReleaseFixture.Run(Test);
    await TvLocalFixture.Run(Test);
    return;
}

if (args.FirstOrDefault() == "--tmdb-access")
{
    var checks = 0;
    await TmdbAccessFixture.Run(Path.GetFullPath("artifacts/tmdb-access-" + Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} TMDB access and retention checks passed."); return;
}

// TMDB through the room server: --tmdb-relay [server dll]. Without a server build, only the app's side is checked.
if (args.FirstOrDefault() == "--tmdb-relay")
{
    var checks = 0;
    await TmdbRelayFixture.Run(File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : Environment.GetEnvironmentVariable("DOTNET_HOST_PATH") ?? "dotnet",
        args.ElementAtOrDefault(1) is { } dll ? Path.GetFullPath(dll) : null, Path.GetFullPath(Path.Combine("artifacts", "tmdb-relay-" + Guid.NewGuid().ToString("N"))), (condition, name) =>
        { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} TMDB relay checks passed."); return;
}
if (args.FirstOrDefault() == "--tmdb-live-probe")
{
    if (!TmdbCredentials.HasBundledKey) throw new Exception("This build has no bundled credential.");
    using var metadata = new MetadataClient(null);
    using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(30));
    var matches = await metadata.SearchAsync("Azumanga Daioh", true, timeout.Token);
    if (matches.Count == 0) throw new Exception("Bundled credential probe returned no matching titles.");
    Console.WriteLine("PASS: bundled BlackPearl credential authenticates a live TMDB title search without a personal key."); return;
}

if (args.FirstOrDefault() == "--peer-media")
{
    var checks = 0;
    await PeerMediaFixture.Run((condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} peer media checks passed."); return;
}

if (args.FirstOrDefault() == "--room-playback-status")
{
    var checks = 0;
    HostRoomFixture.Run((condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    RoomPlaybackStatusFixture.Run((condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    RoomSessionFixture.Run((condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} room playback status checks passed."); return;
}

if (args.FirstOrDefault() == "--room-resilience")
{
    var checks = 0;
    void ResilienceCheck(bool condition, string name) { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; }
    RoomResilienceFixture.Run(ResilienceCheck);
    if (args.Length > 1) await RoomServerFixture.Run(File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : Environment.GetEnvironmentVariable("DOTNET_HOST_PATH") ?? "dotnet", Path.GetFullPath(args[1]),
        Path.GetFullPath(Path.Combine("artifacts", "room-resilience-" + Guid.NewGuid().ToString("N"))), ResilienceCheck);
    Console.WriteLine($"{checks} room resilience checks passed."); return;
}

// The streaming checks against a room service that is already running: --hostless-rooms-at <address>.
if (args.FirstOrDefault() == "--hostless-rooms-at")
{
    var checks = 0;
    await HostlessRoomFixture.RunAt(args[1].TrimEnd('/'), Path.GetFullPath(Path.Combine("artifacts", "hostless-rooms-" + Guid.NewGuid().ToString("N"))), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} hostless room checks passed against a running room service."); return;
}

if (args.FirstOrDefault() == "--phone-remote-try") { await PhoneRemoteFixture.Try(args[1], args[2], args[3], args[4], args[5..]); return; }

if (args.FirstOrDefault() == "--phone-remote")
{
    var checks = 0;
    await PhoneRemoteFixture.Run(File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : Environment.GetEnvironmentVariable("DOTNET_HOST_PATH") ?? "dotnet",
        Path.GetFullPath(args.ElementAtOrDefault(1) ?? "src/BlackPearl.Server/bin/Release/net10.0/BlackPearl.Server.dll"), Path.GetFullPath(Path.Combine("artifacts", "phone-remote-" + Guid.NewGuid().ToString("N"))), (condition, name) =>
        { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} phone remote checks passed."); return;
}

// The room service's log on its own: --server-logs [server dll]. --server-log-volume [server dll] counts the journal lines
// a typical session writes, on this build or an older one. BLACKPEARL_LOG_SESSION_SECONDS sets how long that session
// watches a video (25 s).
if (args.FirstOrDefault() == "--server-logs")
{
    var checks = 0;
    await ServerLogFixture.Run(File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : Environment.GetEnvironmentVariable("DOTNET_HOST_PATH") ?? "dotnet",
        Path.GetFullPath(args.ElementAtOrDefault(1) ?? "src/BlackPearl.Server/bin/Release/net10.0/BlackPearl.Server.dll"), Path.GetFullPath(Path.Combine("artifacts", "server-log-" + Guid.NewGuid().ToString("N"))), (condition, name) =>
        { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} server log checks passed."); return;
}

if (args.FirstOrDefault() == "--server-log-volume")
{
    await ServerLogFixture.Volume(File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : Environment.GetEnvironmentVariable("DOTNET_HOST_PATH") ?? "dotnet",
        Path.GetFullPath(args.ElementAtOrDefault(1) ?? "src/BlackPearl.Server/bin/Release/net10.0/BlackPearl.Server.dll"), Path.GetFullPath(Path.Combine("artifacts", "server-log-volume-" + Guid.NewGuid().ToString("N"))));
    return;
}
if (args.FirstOrDefault() == "--hostless-rooms")
{
    var checks = 0;
    PlaybackDiagnostics.Initialize(Path.GetFullPath(Path.Combine("artifacts", "hostless-rooms-" + Guid.NewGuid().ToString("N"), "logs")));
    await HostlessRoomFixture.Run(File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : Environment.GetEnvironmentVariable("DOTNET_HOST_PATH") ?? "dotnet", Path.GetFullPath(args[1]),
        Path.GetFullPath(Path.Combine("artifacts", "hostless-rooms-" + Guid.NewGuid().ToString("N"))), (condition, name) =>
        { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    await PlaybackDiagnostics.FlushAsync();
    Console.WriteLine($"{checks} hostless room checks passed. Diagnostics: {PlaybackDiagnostics.DirectoryPath}"); return;
}

if (args.FirstOrDefault() == "--metadata-fixes")
{
    var checks = 0;
    await MetadataFixesFixture.Run(Path.GetFullPath("artifacts/metadata-fixes-" + Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} metadata fix checks passed."); return;
}

if (args.FirstOrDefault() == "--metadata-language")
{
    var checks = 0;
    await MetadataLanguageFixture.Run(Path.GetFullPath("artifacts/metadata-language-" + Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} metadata language checks passed."); return;
}

if (args.FirstOrDefault() == "--filename-features") { FilenameReadingFixture.WriteFeatures(args[1], args[2]); return; }

if (args.FirstOrDefault() == "--filename-readings")
{
    var checks = 0;
    await FilenameReadingFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/filename-readings-" + Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} filename reading checks passed."); return;
}

if (args.FirstOrDefault() == "--filename-schemas")
{
    var checks = 0;
    await FilenameSchemaFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/filename-schemas-" + Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} filename schema checks passed."); return;
}

// The diagnostics log on its own: --diagnostic-log.
if (args.FirstOrDefault() == "--diagnostic-log")
{
    var checks = 0;
    await DiagnosticLogFixture.Run(Path.GetFullPath("artifacts/diagnostic-log-" + Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} diagnostic log checks passed."); return;
}

if (args.FirstOrDefault() == "--metadata-diagnostics")
{
    var checks = 0;
    await MetadataDiagnosticsFixture.Run(Path.GetFullPath("artifacts/metadata-diagnostics-" + Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} metadata diagnostic checks passed."); return;
}

if (args.FirstOrDefault() == "--file-details")
{
    void FileDetailsCheck(bool condition, string name) { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); }
    VideoFileDetailsFixture.Run(FileDetailsCheck);
    await LibraryPicturesFixture.Run(Path.GetFullPath("artifacts/library-pictures-" + Guid.NewGuid().ToString("N")), FileDetailsCheck); return;
}

if (args.FirstOrDefault() == "--crash-reports")
{
    Action<bool, string> crashCheck = (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); };
    await CrashReportFixture.Run(crashCheck); MetadataReportFixture.Run(crashCheck); return;
}

if (args.FirstOrDefault() == "--online-subtitles")
{
    var checks = 0;
    await OnlineSubtitlesFixture.Run(Path.GetFullPath(Path.Combine("artifacts", "online-subtitles-" + Guid.NewGuid().ToString("N"))), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} online subtitle checks passed."); return;
}

// Real OpenSubtitles.com: --online-subtitles-live <key file> [download] [video path]. Searches a film and an episode,
// and a video file by its hash; "download" also fetches the best result (it counts against the day's allowance).
if (args.FirstOrDefault() == "--online-subtitles-live")
{
    using var client = new OpenSubtitlesClient(File.ReadAllText(args[1]));
    using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(args.ElementAtOrDefault(2) == "corpus" ? 900 : 90));
    // corpus <json of library items> <languages>: how a library's videos fare, by identity and file hash, as the dialog opens.
    if (args.ElementAtOrDefault(2) == "corpus")
    {
        var items = System.Text.Json.JsonSerializer.Deserialize<MediaItem[]>(File.ReadAllText(args[3]), new System.Text.Json.JsonSerializerOptions(System.Text.Json.JsonSerializerDefaults.Web))!;
        var languages = args[4].Split(',');
        int found = 0, hashed = 0, inFirst = 0, films = 0, filmsFound = 0;
        var watch = Stopwatch.StartNew();
        foreach (var item in items)
        {
            var search = SubtitleSearch.For(item, languages);
            var results = await client.SearchAsync(search, timeout.Token);
            if (!search.IsEpisode) { films++; if (results.Count > 0) filmsFound++; }
            if (results.Count > 0) found++;
            if (results.Any(x => x.MatchesFile)) hashed++;
            if (results.FirstOrDefault() is { } top && languages.Contains(top.Language)) inFirst++;
            var wrong = results.Count(x => search.IsEpisode && x.Feature is { } f && !f.EndsWith($"S{search.Season:00}E{search.Episode:00}"));
            Console.WriteLine($"{(search.IsEpisode ? "episode" : "film   ")} {results.Count,3} results, {results.Count(x => x.MatchesFile)} for the file, {wrong} for another episode: {search.DefaultQuery}");
            await Task.Delay(300);
        }
        Console.WriteLine($"{items.Length} videos in {watch.Elapsed.TotalSeconds:N0} s: {found} with results ({filmsFound}/{films} films, {found - filmsFound}/{items.Length - films} episodes), {hashed} with a result made for the file, {inFirst} with a top result in the first language");
        return;
    }
    var searches = new List<SubtitleSearch>
    {
        new("Inception", ["en", "ru"], null, 2010, TmdbId: "27205"),
        new("Breaking Bad", ["en"], null, 2008, 1, 1, "1396", null, true),
        new("Breaking Bad", ["ru"], Query: "Breaking Bad S01E01"),
    };
    if (args.ElementAtOrDefault(3) is { } video)
        searches.Add(new SubtitleSearch(Path.GetFileNameWithoutExtension(video), ["en", "ru"], video, Query: Path.GetFileNameWithoutExtension(video)));
    OnlineSubtitle? best = null;
    foreach (var search in searches)
    {
        var found = await client.SearchAsync(search, timeout.Token);
        Console.WriteLine($"{search.DefaultQuery} [{string.Join(",", search.Languages)}]{(search.Query is { } q ? " query \"" + q + "\"" : "")}: {found.Count} results, {found.Count(x => x.MatchesFile)} made for the file");
        foreach (var result in found.Take(4)) Console.WriteLine($"  {result.Variant,-6} {result.Release} · {result.Downloads} · {result.Feature} · hash={result.MatchesFile} hi={result.HearingImpaired} forced={result.ForcedOnly} mt={result.MachineTranslated}");
        best ??= found.FirstOrDefault();
    }
    if (args.ElementAtOrDefault(2) == "download" && best is not null)
    {
        var download = await client.DownloadAsync(best, timeout.Token);
        var text = System.Text.Encoding.UTF8.GetString(download.Content);
        Console.WriteLine($"downloaded {download.FileName}: {download.Content.Length} bytes, {download.Remaining} left, renews in {download.Reset}, valid UTF-8: {!text.Contains('�')}");
        Console.WriteLine(string.Join(" | ", text.Split('\n').Take(6).Select(x => x.Trim())));
    }
    return;
}

if (args.FirstOrDefault() == "--track-languages")
{
    TrackLanguageFixture.Run((condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); }); return;
}

if (args.FirstOrDefault() == "--guest-library-peer")
{
    var count = 0;
    // Some checks read what the room recorded.
    PlaybackDiagnostics.Initialize(Path.GetFullPath(Path.Combine("artifacts", "guest-peer-" + Guid.NewGuid().ToString("N"), "logs")));
    await GuestLibraryPeerFixture.RunIsolated(File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : "dotnet",
        Path.GetFullPath("src/BlackPearl.Server/bin/Release/net10.0/BlackPearl.Server.dll"),
        Path.Combine("artifacts", "guest-peer-" + Guid.NewGuid().ToString("N")), Path.GetFullPath(args[1]),
        (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; });
    Console.WriteLine($"{count} guest peer checks passed."); return;
}

if (args.FirstOrDefault() == "--shared-library")
{
    var checks = 0;
    SharedLibraryFixture.Run((condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} shared library checks passed."); return;
}

if (args.FirstOrDefault() == "--episode-playback")
{
    var checks = 0;
    EpisodePlaybackFixture.Run((condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} episode continuation and watched-state checks passed."); return;
}

if (args.FirstOrDefault() == "--shuffle")
{
    var checks = 0;
    ShuffleOrderFixture.Run((condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} shuffle checks passed."); return;
}

if (args.FirstOrDefault() == "--opened-files")
{
    var checks = 0;
    OpenedFileFixture.Run((condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} opened file checks passed."); return;
}

if (args.FirstOrDefault() == "--metadata-discovery")
{
    var checks = 0;
    await MetadataDiscoveryFixture.Run(Path.Combine("artifacts/metadata-discovery", Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} metadata discovery checks passed."); return;
}

if (args.FirstOrDefault() == "--metadata-cache")
{
    var checks = 0;
    await MetadataCacheFixture.Run(Path.Combine("artifacts/metadata-cache-check", Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} metadata cache checks passed."); return;
}

if (args.FirstOrDefault() == "--voice")
{
    var checks = 0;
    void VoiceCheck(bool condition, string name) { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; }
    VoiceFixture.RunUnits(VoiceCheck);
    if (!args.Contains("--units"))
        await VoiceFixture.RunIsolated(File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : "dotnet",
            Path.GetFullPath("src/BlackPearl.Server/bin/Release/net10.0/BlackPearl.Server.dll"), Path.GetFullPath(Path.Combine("artifacts", "voice-" + Guid.NewGuid().ToString("N"))), VoiceCheck);
    Console.WriteLine($"{checks} voice checks passed."); return;
}

if (args.FirstOrDefault() == "--library-snapshot")
{
    var store = new LibraryStore(Path.GetFullPath(args[1]));
    await File.WriteAllTextAsync(Path.GetFullPath(args[2]), Wire.Serialize(store.All()));
    Console.WriteLine($"Library snapshot: {store.All().Count} files, {LibraryCatalog.Browse(store.All()).Count} cards."); return;
}

if (args.FirstOrDefault() == "--metadata-recovery")
{
    var checks = 0;
    await MetadataRecoveryFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/metadata-recovery-check"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} metadata recovery checks passed."); return;
}

if (args.FirstOrDefault() == "--metadata-evidence")
{
    var checks = 0;
    await MetadataEvidenceFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/metadata-evidence-" + Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} metadata evidence checks passed."); return;
}

if (args.FirstOrDefault() == "--episode-artwork")
{
    var checks = 0;
    await EpisodeArtworkFixture.Run(Path.GetFullPath(args[1]), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} episode artwork checks passed."); return;
}

if (args.FirstOrDefault() == "--refresh-metadata")
{
    var data = Path.GetFullPath(args[1]); var report = Path.GetFullPath(args[2]); Directory.CreateDirectory(report);
    var store = new LibraryStore(data); var before = store.All();
    await File.WriteAllTextAsync(Path.Combine(report, "before-refresh.json"), Wire.Serialize(before));
    var selected = before.Where(x => x.Available && !x.IsExtra && !x.IsVirtual).GroupBy(LibraryIdentity.ShowKey)
        .Where(g => args.Length > 3 ? System.Text.RegularExpressions.Regex.IsMatch(g.First().DisplayTitle, args[3], System.Text.RegularExpressions.RegexOptions.IgnoreCase) :
            !g.Any(x => ArtworkCache.IsUsable(x.SeriesPoster) || ArtworkCache.IsUsable(x.Poster)) || !g.Any(x => !string.IsNullOrWhiteSpace(x.Overview)))
        .SelectMany(g => g).ToArray();
    var temporary = Path.Combine(report, "refresh-" + Guid.NewGuid().ToString("N")); var subset = new LibraryStore(temporary);
    MetadataOptions.Load(store).Save(subset); foreach (var entry in selected) subset.Save(entry);
    Console.WriteLine($"Refreshing {selected.Length} files in {selected.GroupBy(LibraryIdentity.ShowKey).Count()} title groups.");
    var progress = new Progress<string>(Console.WriteLine);
    var summary = await AutomaticArtwork.FetchAsync(subset, data, null, progress, default);
    File.Copy(Path.Combine(data,"metadata-fetch-report.json"),Path.Combine(report,"metadata-fetch-report.json"),true);
    foreach (var entry in subset.All()) store.Save(entry);
    await File.WriteAllTextAsync(Path.Combine(report, "after-refresh.json"), Wire.Serialize(store.All()));
    Console.WriteLine(summary); return;
}

if (args.FirstOrDefault() == "--grouping-audit")
{
    var checks = 0;
    await GroupingAuditFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/grouping-audit-check"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} grouping audit checks passed."); return;
}

if (args.FirstOrDefault() == "--episode-order")
{
    var checks = 0;
    await EpisodeOrderFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/episode-order"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} episode order checks passed."); return;
}

if (args.FirstOrDefault() == "--metadata-pipeline")
{
    var checks = 0;
    await MetadataPipelineFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/metadata-pipeline"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} metadata pipeline checks passed."); return;
}

if (args.FirstOrDefault() == "--library-versions")
{
    var checks = 0;
    await LibraryVersionsFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/library-versions-check"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} library version and extras checks passed."); return;
}

if (args.FirstOrDefault() == "--library-rows")
{
    var checks = 0;
    LibraryRowsFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/library-rows-check"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} library row reading checks passed."); return;
}

if (args.FirstOrDefault() == "--missing-episodes")
{
    var checks = 0;
    MissingEpisodesFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/missing-episodes-check"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} missing episode checks passed."); return;
}

if (args.FirstOrDefault() == "--acquisition-plugins")
{
    var checks = 0;
    await AcquisitionPluginsFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/acquisition-plugins-check"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} acquisition plugin checks passed."); return;
}

if (args.FirstOrDefault() == "--episode-following")
{
    var checks = 0;
    await EpisodeFollowingFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/episode-following-check"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} auto-download checks passed."); return;
}

if (args.FirstOrDefault() == "--wanted-titles")
{
    var checks = 0;
    await WantedTitlesFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/wanted-titles-check"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} wanted title checks passed."); return;
}

if (args.FirstOrDefault() == "--library-ingestion")
{
    var checks = 0;
    await LibraryIngestionFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/library-ingestion-check"), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} library ingestion checks passed."); return;
}

if (args.FirstOrDefault() == "--music-library")
{
    var checks = 0;
    await MusicLibraryFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/music-library-" + Guid.NewGuid().ToString("N")), (condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} music library checks passed."); return;
}

if (args.FirstOrDefault() == "--library-search")
{
    var checks = 0;
    await LibrarySearchFixture.Run((condition, name) =>
    { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); checks++; });
    Console.WriteLine($"{checks} library search checks passed."); return;
}

if (args.FirstOrDefault() == "--ui-fixture")
{
    var directory = Path.GetFullPath(args[1]); Directory.CreateDirectory(directory);
    var mediaDirectory = Path.Combine(directory, "media"); Directory.CreateDirectory(mediaDirectory);
    VideoFixture.Write(Path.Combine(mediaDirectory, "Test Movie (2026).avi"), 120);
    VideoFixture.Write(Path.Combine(mediaDirectory, "Test Show S01E01.avi"), 120);
    VideoFixture.Write(Path.Combine(mediaDirectory, "Test Show S01E02.avi"), 120);
    await File.WriteAllBytesAsync(Path.Combine(mediaDirectory, "poster.png"), ArtworkFixture.Png);
    var store = new LibraryStore(directory);
    store.Setting("folders", Wire.Serialize(new[] { new LibraryFolder(mediaDirectory) }));
    store.Setting("artwork", "false"); store.Setting("name", "Review Host"); store.Setting("server", "http://localhost:5127");
    await store.ScanAsync([new(mediaDirectory)]);
    store.Save(new("missing", Path.Combine(mediaDirectory, "Missing.avi"), "Unavailable Video", "Movie", Available: false));
    Console.WriteLine(directory); return;
}

if (args.FirstOrDefault() == "--desktop-artwork")
{
    var directory = Path.GetFullPath("artifacts/desktop-artwork-check");
    var store = new LibraryStore(directory);
    await store.ScanAsync([new(Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.UserProfile), "Desktop"), "Mixed")]);
    if (!args.Contains("--scan-only")) Console.WriteLine(await AutomaticArtwork.FetchAsync(store, directory, null, new Progress<string>(Console.WriteLine), CancellationToken.None));
    foreach (var group in store.All().Where(x => x.Available).GroupBy(x => x.DisplayTitle)) Console.WriteLine($"{group.Key} | year={group.First().Year} | episodes={group.Count()} | poster={group.Any(x => File.Exists(x.Poster))}");
    return;
}

if (args.FirstOrDefault() == "--live-classification")
{
    var directory = Path.GetFullPath("artifacts/live-classification-check"); var store = new LibraryStore(directory);
    store.Save(new("anime-series", Path.Combine(directory, "Death Note S01E01.mkv"), "Death Note", "Show", 2006, "Death Note", 1, 1));
    store.Save(new("anime-film", Path.Combine(directory, "Spirited Away.mkv"), "Spirited Away", "Movie", 2001));
    store.Save(new("regular-series", Path.Combine(directory, "Breaking Bad S01E01.mkv"), "Breaking Bad", "Anime", 2008, "Breaking Bad", 1, 1));
    Console.WriteLine(await AutomaticArtwork.FetchAsync(store, directory, null, new Progress<string>(Console.WriteLine), CancellationToken.None, force: true));
    foreach (var item in store.All()) Console.WriteLine(item.DisplayTitle + " -> " + item.Kind + " (" + item.MetadataType + ")");
    Environment.ExitCode = store.All().Single(x => x.Id == "anime-series").Kind == "Anime" && store.All().Single(x => x.Id == "anime-film").Kind == "Anime" && store.All().Single(x => x.Id == "regular-series").Kind == "Show" ? 0 : 1;
    return;
}

if (args.FirstOrDefault() == "--live-artwork")
{
    var directory = Path.GetFullPath("artifacts/live-artwork-check");
    var store = new LibraryStore(directory);
    store.Save(new("live-show", Path.Combine(directory, "Breaking Bad S01E01.mkv"), "Breaking Bad", "Show", 2008, "Breaking Bad", 1, 1));
    store.Save(new("live-movie", Path.Combine(directory, "The Matrix (1999).mkv"), "The Matrix", "Movie", 1999));
    Console.WriteLine(await AutomaticArtwork.FetchAsync(store, directory, null, new Progress<string>(Console.WriteLine), CancellationToken.None, force: true));
    var liveEpisode = store.All().Single(x => x.Id == "live-show");
    Console.WriteLine("Episode metadata: " + liveEpisode.EpisodeTitle + " · season overview=" + !string.IsNullOrWhiteSpace(liveEpisode.SeasonOverview) + " · episode overview=" + !string.IsNullOrWhiteSpace(liveEpisode.EpisodeOverview) + " · episode artwork=" + File.Exists(liveEpisode.EpisodePoster));
    if (string.IsNullOrWhiteSpace(liveEpisode.EpisodeTitle) || string.IsNullOrWhiteSpace(liveEpisode.EpisodeOverview) || !File.Exists(liveEpisode.EpisodePoster)) { Environment.ExitCode = 1; return; }
    foreach (var item in store.All()) Console.WriteLine(item.DisplayTitle + ": " + (File.Exists(item.Poster) ? "image cached" : "no image") + " · overview=" + !string.IsNullOrWhiteSpace(item.Overview));
    Environment.ExitCode = store.All().All(x => File.Exists(x.Poster) && !string.IsNullOrWhiteSpace(x.Overview)) ? 0 : 1; return;
}

if (args.FirstOrDefault() == "--seed-ui")
{
    var folder = Path.GetFullPath("artifacts/demo-media"); Directory.CreateDirectory(folder);
    VideoFixture.Write(Path.Combine(folder, "BlackPearl Test.avi"));
    var ui = new LibraryStore(Path.GetFullPath("artifacts/ui-profile"));
    ui.Setting("folders", Wire.Serialize(new[] { new LibraryFolder(folder, "Movie") }));
    await ui.ScanAsync([new(folder, "Movie")]);
    Console.WriteLine("Isolated UI fixture prepared."); return;
}

if (args.FirstOrDefault() == "--turn-tls")
{
    Action<bool, string> turnCheck = (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); };
    await TurnOverTlsFixture.Run(turnCheck);
    if (args.Length > 1) await TurnOverTlsFixture.Live(args[1], turnCheck);
    return;
}
if (args.FirstOrDefault() == "--relay-streaming")
{
    await RelayStreamingFixture.Run(args[1], (condition, name) => {
        if (!condition) throw new Exception("FAIL: " + name);
        Console.WriteLine("PASS: " + name);
    });
    return;
}
if (args.FirstOrDefault() == "--streaming-audio")
{
    var checks = 0;
    await StreamingAudioFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? "artifacts/streaming-audio"), (condition, name) =>
    {
        if (!condition) throw new Exception("FAIL: " + name);
        Console.WriteLine("PASS: " + name); checks++;
    }, int.TryParse(args.ElementAtOrDefault(2), out var cacheMs) ? cacheMs : MediaStreaming.NetworkCacheMs);
    Console.WriteLine($"{checks} streaming audio checks passed.");
    return;
}
if (args.FirstOrDefault() == "--read-ahead")
{
    await MediaCacheFixture.Run((condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); });
    await ReadAheadFixture.Run((condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); });
    return;
}
if (args.FirstOrDefault() == "--buffer-run") { await BufferRunFixture.Run(args); return; }
if (args.FirstOrDefault() == "--stream-frame") { await StreamQualityFixture.Frame(args); return; }
if (args.FirstOrDefault() == "--stream-quality")
{
    var checks = 0;
    await StreamQualityFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? Path.Combine("artifacts", "stream-quality-" + Guid.NewGuid().ToString("N")[..8])), (condition, name) =>
    {
        if (!condition) throw new Exception("FAIL: " + name);
        Console.WriteLine("PASS: " + name); checks++;
    });
    Console.WriteLine($"{checks} stream quality checks passed.");
    return;
}
if (args.FirstOrDefault() == "--phone-sound")
{
    var checks = 0;
    await PhoneSoundFixture.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? Path.Combine("artifacts", "phone-sound-" + Guid.NewGuid().ToString("N")[..8])), (condition, name) =>
    {
        if (!condition) throw new Exception("FAIL: " + name);
        Console.WriteLine("PASS: " + name); checks++;
    });
    Console.WriteLine($"{checks} phone sound checks passed.");
    return;
}
if (args.FirstOrDefault() == "--forward-buffer")
{
    await ForwardBufferFixture.Run(args[1], (condition, name) =>
    {
        if (!condition) throw new Exception("FAIL: " + name);
        Console.WriteLine("PASS: " + name);
    });
    return;
}
// "--part 1" runs the first half of the suite and "--part 2" the rest, each taking about half the time, so CI can run
// them on two runners. Without it the whole suite runs.
var partAt = Array.IndexOf(args, "--part");
var part = partAt < 0 ? 0 : int.Parse(args[partAt + 1]);
if (part is not (0 or 1 or 2)) throw new ArgumentException("--part must be 1 or 2");
var root = Path.GetFullPath(args.Where((_, i) => partAt < 0 || (i != partAt && i != partAt + 1)).FirstOrDefault() ?? "artifacts/smoke");
Directory.CreateDirectory(root);
PlaybackDiagnostics.Initialize(Path.Combine(root, "session-logs"));
int passed = 0;
void Check(bool condition, string name) { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); passed++; }
if (part != 2)
{
    await MetadataDiagnosticsFixture.Run(Path.Combine(root, "metadata-diagnostics"), Check);
    await MetadataFixesFixture.Run(Path.Combine(root, "metadata-fixes"), Check);
    await MetadataLanguageFixture.Run(Path.Combine(root, "metadata-language"), Check);
    TrackLanguageFixture.Run(Check);
    await OnlineSubtitlesFixture.Run(Path.Combine(root, "online-subtitles"), Check);
    VideoFileDetailsFixture.Run(Check);
    await LibraryPicturesFixture.Run(Path.Combine(root, "library-pictures"), Check);
    EpisodePlaybackFixture.Run(Check);
    ShuffleOrderFixture.Run(Check);
    OpenedFileFixture.Run(Check);
    await DiagnosticLogFixture.Run(Path.Combine(root, "diagnostic-log"), Check);
    await CrashReportFixture.Run(Check);
    MetadataReportFixture.Run(Check);
    await RecoveryFixture.Run(Check);
    await MediaCacheFixture.Run(Check);
    await ReadAheadFixture.Run(Check);
    await BridgeShutdownFixture.Run(Check);
    await LibrarySearchFixture.Run(Check);
    await MetadataPipelineFixture.Run(Path.Combine(root, "metadata-pipeline"), Check);
    await EpisodeOrderFixture.Run(Path.Combine(root, "episode-order"), Check);
    await MetadataRecoveryFixture.Run(Path.Combine(root, "metadata-recovery"), Check);
    await MetadataEvidenceFixture.Run(Path.Combine(root, "metadata-evidence"), Check);
}
if (part == 1)
{
    Console.WriteLine($"{passed} checks passed (part 1 of 2).");
    return;
}
await MetadataCacheFixture.Run(Path.Combine(root, "metadata-cache"), Check);
await EpisodeArtworkFixture.Run(Path.Combine(root, "episode-artwork"), Check);
await LibraryIngestionFixture.Run(Path.Combine(root, "ingestion"), Check);
await MusicLibraryFixture.Run(Path.Combine(root, "music-library"), Check);
await LibraryVersionsFixture.Run(Path.Combine(root, "library-versions"), Check);
LibraryRowsFixture.Run(Path.Combine(root, "library-rows"), Check);
await WantedTitlesFixture.Run(Path.Combine(root, "wanted-titles"), Check);
MissingEpisodesFixture.Run(Path.Combine(root, "missing-episodes"), Check);
await AcquisitionPluginsFixture.Run(Path.Combine(root, "acquisition-plugins"), Check);
await EpisodeFollowingFixture.Run(Path.Combine(root, "episode-following"), Check);
await FilenameSchemaFixture.Run(Path.Combine(root, "filename-schemas"), Check);
await FilenameReadingFixture.Run(Path.Combine(root, "filename-readings"), Check);
await GroupingAuditFixture.Run(Path.Combine(root, "grouping-audit"), Check);
HostRoomFixture.Run(Check);
RoomPlaybackStatusFixture.Run(Check);
RoomSessionFixture.Run(Check);
RoomResilienceFixture.Run(Check);
RoomTrackFixture.Run(Check);
SharedLibraryFixture.Run(Check);
await StreamingAudioFixture.Run(Path.Combine(root, "streaming-audio"), Check);
await ForwardBufferFixture.Run(Path.Combine(root, "forward-buffer"), Check);
await StreamQualityFixture.Run(Path.Combine(root, "stream-quality"), Check);
await PhoneSoundFixture.Run(Path.Combine(root, "phone-sound"), Check);
await PeerMediaFixture.Run(Check);
await TurnOverTlsFixture.Run(Check);
Check(MediaBridge.TryRange("bytes=-30", 100, out var s, out var e) && s == 70 && e == 99, "suffix byte ranges");
Check(MediaBridge.TryRange("bytes=40-999", 100, out s, out e) && s == 40 && e == 99, "range end clamped");
Check(!MediaBridge.TryRange("bytes=100-", 100, out _, out _) && !MediaBridge.TryRange("bytes=0-1,3-4", 100, out _, out _), "invalid ranges rejected");
var episode = FileNames.Parse(Path.Combine(root, "[Group] Example.Show.S02E03.1080p.mkv"));
Check(episode.Series == "Example Show" && episode.Season == 2 && episode.Episode == 3, "series filename parsing");
Check(FileNames.Parse(Path.Combine(root, "[Group] Anime - 12 [1080p].mkv"), "Anime").Episode == 12, "anime episode parsing");
var mixedAnime = FileNames.Parse(Path.Combine(root, "[SubsPlease] Super no Ura de Yani Suu Futari - 01 (1080p) [B9F7B295].mkv"), "Mixed");
Check(mixedAnime.Series == "Super no Ura de Yani Suu Futari" && mixedAnime.Episode == 1 && mixedAnime.Kind == "Anime", "Mixed libraries recognize anime release episodes");
Check(SyncMath.TargetPosition(new(1, "a", true, 2000, 1000), 1500) == 2500, "clock based playback target");
var bytes = RandomNumberGenerator.GetBytes(2 * 1024 * 1024 + 57);
var path = Path.Combine(root, "fixture.mp4"); await File.WriteAllBytesAsync(path, bytes);
var library = new LibraryStore(Path.Combine(root, "db"));
await library.ScanAsync([new(root, "Movie")]);
Check(library.All().Any(x => x.Path == path && x.Available), "SQLite scan persistence");
var localPoster = Path.ChangeExtension(path, ".png");
await File.WriteAllBytesAsync(localPoster, Convert.FromBase64String("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aXioAAAAASUVORK5CYII="));
Check(FileNames.Parse(path).Poster == localPoster, "PNG sidecar poster discovery");
var indexed = library.All().Single(x => x.Path == path);
var correctedPath = Path.Combine(root, "Original Show S01E02.mkv");
await File.WriteAllBytesAsync(correctedPath, bytes);
await library.ScanAsync([new(root, "Mixed")]);
var corrected = library.All().Single(x => x.Path == correctedPath);
library.Save(corrected with { Title = "Corrected Show", Series = "Corrected Show", Matched = true });
await library.ScanAsync([new(root, "Mixed")]);
Check(library.All().Single(x => x.Path == correctedPath).Series == "Corrected Show", "manual series match survives rescan");
var invitationAddress = RoomAddress.Parse(" https://example.com#abcdef0123456789abcdef01 ", "http://localhost:5000");
Check(invitationAddress.Server == "https://example.com" && invitationAddress.Code == "ABCDEF0123456789ABCDEF01", "invitation link chooses its own server and normalizes code");
foreach (var invalid in new[] { "garbage", "https://example.com#", "http://example.com#ABCDEF0123456789ABCDEF01", "https://user:password@example.com#ABCDEF0123456789ABCDEF01" })
{
    bool invalidRejected = false; try { RoomAddress.Parse(invalid, "https://example.com"); } catch (ArgumentException) { invalidRejected = true; }
    Check(invalidRejected, "malformed or unsafe invitation rejected before connection");
}
library.Save(indexed with { Matched = true, Poster = Path.Combine(root, "missing-poster.jpg") });
await library.ScanAsync([new(root, "Movie")]);
Check(library.All().Single(x => x.Path == path).Poster == localPoster, "rescan recovers a missing matched poster from local artwork");
var catalogRoot = Path.Combine(root, "catalog"); Directory.CreateDirectory(catalogRoot);
var showFolder = Path.Combine(catalogRoot, "Example Show (2020)"); var seasonFolder = Path.Combine(showFolder, "Season 02"); Directory.CreateDirectory(seasonFolder);
await File.WriteAllBytesAsync(Path.Combine(showFolder, "poster.png"), ArtworkFixture.Png);
await File.WriteAllBytesAsync(Path.Combine(seasonFolder, "poster.jpg"), ArtworkFixture.Png);
var folderEpisode = FileNames.Parse(Path.Combine(seasonFolder, "S02E03.mkv"));
Check(folderEpisode.Series == "Example Show" && folderEpisode.Season == 2 && folderEpisode.SeriesPoster == Path.Combine(showFolder, "poster.png"), "series folder names and parent posters recognized");
var catalogItems = new[] { folderEpisode, folderEpisode with { Id = "second", Season = 1, Episode = 10 }, folderEpisode with { Id = "third", Season = 1, Episode = 2 } };
Check(LibraryCatalog.Browse(catalogItems).Single().Level == "series" && LibraryCatalog.Browse(catalogItems, "Example Show", "Show").Select(x => x.Season).SequenceEqual(new int?[] { 1, 2 }), "show to season hierarchy sorted numerically");
Check(LibraryCatalog.Browse(catalogItems, "Example Show", "Show", 1).Select(x => x.Media.Episode).SequenceEqual(new int?[] { 2, 10 }), "season contains only its episodes in numeric order");
var seasonCard = LibraryCatalog.Browse(catalogItems, "Example Show", "Show").First();
Check(LibraryCatalog.CardItems(catalogItems, seasonCard).Select(x => x.Episode).SequenceEqual(new int?[] { 2, 10 }), "season queue adds every episode in order");
Check(LibraryCatalog.CardItems(catalogItems, LibraryCatalog.Browse(catalogItems).Single()).Select(x => x.Episode).SequenceEqual(new int?[] { 2, 10, 3 }), "show queue orders seasons then episodes");
Check(LibraryCatalog.Search(catalogItems, "Episode 10", "Example Show", "Show", 1).Single().Media.Id == "second", "episode search preserves season scope");
Check(LibraryCatalog.Search(catalogItems, "Season 2", "Example Show", "Show").Single().Season == 2, "show search matches season labels");
var playbackEntries = new[] { "first", "missing", "last" };
var cursorIndex = QueuePlayback.FindNext(playbackEntries, -1, 1, x => x != "missing");
Check(cursorIndex == 0 && QueuePlayback.FindNext(playbackEntries, cursorIndex, 1, x => x != "missing") == 2, "queue advances without deleting entries and skips unavailable videos");
Check(QueuePlayback.FindNext(playbackEntries, 2, -1, x => x != "missing") == 0 && playbackEntries.Length == 3, "previous video preserves queue contents");
Check(QueuePlayback.FindNext(playbackEntries, 2, 1, _ => true) == -1 && QueuePlayback.FindNext(playbackEntries, 0, -1, _ => true) == -1, "queue stops at first and last videos");
var persistentRegistryPath = Path.Combine(root, "persistent-registry");
var registry = new PersistentRooms(persistentRegistryPath); var reusableCode = Convert.ToHexString(RandomNumberGenerator.GetBytes(12));
var ownerKey = registry.Create(reusableCode);
Check(new PersistentRooms(persistentRegistryPath).All().Single().HostKeyHash == PersistentRooms.Hash(ownerKey), "a room's creator survives a registry restart");
registry.Update(reusableCode, [new("member-hash", "Guest")], [new("removed-hash", "Removed")], "Movie night");
var restoredRoom = new PersistentRooms(persistentRegistryPath).All().Single();
Check(restoredRoom.Guests?.Single().Name == "Guest" && restoredRoom.Banned?.Single().Id == "removed-hash", "a room's members and the people removed from it survive a registry restart");
Check(restoredRoom.Name == "Movie night", "a room's name survives a registry restart");
Check(!Wire.Serialize(registry.All()).Contains(ownerKey), "the server stores only the hash of the creator's key");
// A room saved by a server from before rooms lost their host: its admitted guests are its members.
new LibraryStore(persistentRegistryPath).Setting("persistentRoom:LEGACY", """{"code":"LEGACY","hostKeyHash":"AB","approvedGuests":["old-guest"],"sharedControls":true,"guests":[{"id":"old-guest","name":"Old guest"}],"name":"Old room"}""");
Check(new PersistentRooms(persistentRegistryPath).All().Single(x => x.Code == "LEGACY") is { Banned: null, Name: "Old room" } legacyRoom && legacyRoom.Guests!.Single().Id == "old-guest", "rooms saved by an older server load with their guests as members");
var queueDefinition = new SavedQueue("test", "Weekend", ["third", "second", "third"]);
library.Setting("queues", Wire.Serialize(new[] { queueDefinition }));
Check(Wire.Read<SavedQueue[]>(new LibraryStore(Path.Combine(root, "db")).Setting("queues")!).Single().MediaIds.SequenceEqual(queueDefinition.MediaIds), "saved queue persists order and duplicate entries");
var exclusionRoot = Path.Combine(root, "exclusion-check");
var excludedPath = Path.Combine(exclusionRoot, "excluded"); var siblingPath = Path.Combine(exclusionRoot, "excluded-sibling");
Directory.CreateDirectory(excludedPath); Directory.CreateDirectory(siblingPath);
await File.WriteAllBytesAsync(Path.Combine(excludedPath, "Hidden.mp4"), bytes);
await File.WriteAllBytesAsync(Path.Combine(siblingPath, "Visible.mp4"), bytes);
var exclusionStore = new LibraryStore(Path.Combine(root, "exclusion-db"));
await exclusionStore.ScanAsync([new(exclusionRoot)]);
await exclusionStore.ScanAsync([new(exclusionRoot)], exclusions: [excludedPath]);
Check(exclusionStore.All().Count == 1 && exclusionStore.All().Single().Title == "Visible", "excluded folder removed while similarly named sibling remains");
await exclusionStore.ScanAsync([new(exclusionRoot)]);
Check(exclusionStore.All().Count == 2, "removing exclusion restores videos on rescan");
exclusionStore.Prune([new(siblingPath)]);
Check(exclusionStore.All().Count == 1, "removing root retains videos covered by another library folder");
exclusionStore.Prune([]);
Check(exclusionStore.All().Count == 0, "removing last library folder deletes indexed titles");
var artworkStore = new LibraryStore(Path.Combine(root, "automatic-artwork"));
artworkStore.Save(new("show1", Path.Combine(root, "show1.mkv"), "Example Show", "Show", 2020, "Example Show", 1, 1));
artworkStore.Save(new("show2", Path.Combine(root, "show2.mkv"), "Example Show", "Show", 2020, "Example Show", 2, 1));
artworkStore.Save(new("movie1", Path.Combine(root, "movie1.mkv"), "Example Movie", "Movie", 2020));
using (var artworkHttp = new HttpClient(new ArtworkFixture()))
{
    await AutomaticArtwork.FetchAsync(artworkStore, Path.Combine(root, "automatic-artwork"), null, null, CancellationToken.None, artworkHttp);
    Check(artworkStore.All().All(x => File.Exists(x.Poster) && x.PosterSource is not null), "token-free movie and series posters downloaded and persisted");
    Check(artworkStore.All().Where(x => x.Series is not null).Select(x => x.SeriesPoster).Distinct().Count() == 1, "automatic series artwork shared across seasons");
    Check(artworkStore.All().Where(x => x.Series is not null).All(x => x.Overview == "A show & its story."), "series overviews strip HTML and decode entities across seasons");
    Check(artworkStore.All().Single(x => x.Id == "movie1").Overview == "A movie and its story.", "movie overview persisted from Wikipedia extract");
    var posterBefore = artworkStore.All().First(x => x.Series is not null).Poster;
    foreach (var entry in artworkStore.All()) artworkStore.Save(entry with { Overview = null, Matched = true });
    await AutomaticArtwork.FetchAsync(artworkStore, Path.Combine(root, "automatic-artwork"), null, null, CancellationToken.None, artworkHttp);
    Check(artworkStore.All().All(x => !string.IsNullOrWhiteSpace(x.Overview)) && artworkStore.All().First(x => x.Series is not null).Poster == posterBefore, "backfill overviews for matched titles without replacing existing posters");
    var custom = artworkStore.All().Single(x => x.Id == "movie1"); artworkStore.Save(custom with { Overview = "Custom overview" });
    await AutomaticArtwork.FetchAsync(artworkStore, Path.Combine(root, "automatic-artwork"), null, null, CancellationToken.None, artworkHttp);
    Check(artworkStore.All().Single(x => x.Id == "movie1").Overview == "Custom overview", "existing overview survives automatic metadata fetch");
}
var classificationDirectory = Path.Combine(root, "classified-library"); Directory.CreateDirectory(classificationDirectory);
var classifiedAnimePath = Path.Combine(classificationDirectory, "Example Show S01E01.mkv");
var classifiedMoviePath = Path.Combine(classificationDirectory, "Example Movie (2020).mkv");
await File.WriteAllBytesAsync(classifiedAnimePath, [0]); await File.WriteAllBytesAsync(classifiedMoviePath, [0]);
var classificationStore = new LibraryStore(Path.Combine(root, "classification-db"));
await classificationStore.ScanAsync([new(classificationDirectory, "Show")]);
using (var classificationHttp = new HttpClient(new ArtworkFixture(anime: true, animatedMovie: true)))
    await AutomaticArtwork.FetchAsync(classificationStore, Path.Combine(root, "classification-db"), null, null, CancellationToken.None, classificationHttp);
var classifiedAnime = classificationStore.All().Single(x => x.Path == classifiedAnimePath);
var classifiedMovie = classificationStore.All().Single(x => x.Path == classifiedMoviePath);
Check(classifiedAnime.Kind == "Anime" && classifiedAnime.MetadataKind == "Anime" && classifiedAnime.Series == "Example Show", "Japanese animation metadata reclassifies show filenames as Anime");
Check(classifiedMovie.Kind == "Anime" && classifiedMovie.MetadataType == "movie" && classifiedMovie.Series is null && classifiedMovie.Episode is null, "anime film metadata keeps film separate from show hierarchy");
await classificationStore.ScanAsync([new(classificationDirectory, "Movie")]);
Check(classificationStore.All().All(x => x.Kind == "Anime") && classificationStore.All().Single(x => x.Path == classifiedMoviePath).Series is null, "metadata classification and film hierarchy survive rescan and folder category changes");
var standaloneStore = new LibraryStore(Path.Combine(root, "standalone-classification"));
standaloneStore.Save(new("standalone", Path.Combine(root, "standalone.mkv"), "Example Show", "Movie", 2020, Poster: localPoster, Overview: "Existing summary"));
using (var standaloneHttp = new HttpClient(new ArtworkFixture()))
    await AutomaticArtwork.FetchAsync(standaloneStore, Path.Combine(root, "standalone-classification"), null, null, CancellationToken.None, standaloneHttp);
Check(standaloneStore.All().Single().Kind == "Show" && standaloneStore.All().Single().Series == "Example Show" && standaloneStore.All().Single().Poster == localPoster, "metadata classifies movies without episode patterns as shows while preserving artwork");
var ambiguousStore = new LibraryStore(Path.Combine(root, "ambiguous-classification"));
ambiguousStore.Save(new("ambiguous", Path.Combine(root, "ambiguous.mkv"), "Example Show", "Movie", 2020));
using (var ambiguousHttp = new HttpClient(new ArtworkFixture(ambiguous: true)))
    await AutomaticArtwork.FetchAsync(ambiguousStore, Path.Combine(root, "ambiguous-classification"), null, null, CancellationToken.None, ambiguousHttp);
Check(ambiguousStore.All().Single().Kind == "Movie" && ambiguousStore.All().Single().MetadataKind is null, "ambiguous movie and show match retains fallback classification");
using (var westernAnimation = System.Text.Json.JsonDocument.Parse("""{"type":"Animation","language":"English","network":{"country":{"code":"US"}}}"""))
    Check(MetadataClassification.Tvmaze(westernAnimation.RootElement) == "Show", "Western animation stays Show rather than Anime");
using (var animeTmdb = System.Text.Json.JsonDocument.Parse("""{"genres":[{"id":16}],"original_language":"ja"}"""))
    Check(MetadataClassification.Tmdb(animeTmdb.RootElement, "movie") == "Anime", "TMDB Japanese animated films classify as Anime");
using (var liveActionTmdb = System.Text.Json.JsonDocument.Parse("""{"genres":[{"id":18}],"original_language":"ja","origin_country":["JP"]}"""))
    Check(MetadataClassification.Tmdb(liveActionTmdb.RootElement, "tv") == "Show", "Japanese live action stays Show");
using (var animeMatcher = new MetadataClient("fixture-token", new TmdbFixture(anime: true)))
{
    var match = await animeMatcher.MatchAsync(new("a", "a.mkv", "Example Show", "Show", 2020, "Example Show", 1, 1));
    Check(match?.Kind == "Anime" && match.Type == "tv", "TMDB fetches animation and origin metadata before classifying");
}
using (var movieMatcher = new MetadataClient("fixture-token", new TmdbFixture(movie: true)))
{
    var match = await movieMatcher.MatchAsync(new("m", "m.mkv", "Example Movie", "Show", 2020));
    Check(match?.Kind == "Movie" && match.Type == "movie", "TMDB searches movie and show metadata regardless of folder category");
}
using (var ambiguousMatcher = new MetadataClient("fixture-token", new TmdbFixture(ambiguous: true)))
{
    Check(await ambiguousMatcher.MatchAsync(new("b", "b.mkv", "Example Show", "Movie", 2020)) is null, "TMDB ambiguous standalone titles require a manual match");
}
// Season and episode metadata are independent of the show's shared overview.
var enriched = artworkStore.All().Single(x => x.Id == "show1");
Check(enriched.EpisodeTitle == "Pilot" && enriched.EpisodeOverview == "Episode one & its plot." && enriched.SeasonOverview == "Season one story.", "TVmaze saves distinct episode and season metadata");
Check(enriched.AirDate == "2020-01-01" && enriched.RuntimeMinutes == 45 && File.Exists(enriched.EpisodePoster) && File.Exists(enriched.SeasonPoster), "episode dates runtimes and separate artwork cached");
Check(artworkStore.All().Single(x => x.Id == "show2").EpisodeTitle == "Return", "episode matching uses both season and episode numbers");
Check(LibraryCatalog.Browse(artworkStore.All(), "Example Show", "Show", 1).Single().DisplayTitle.Contains("Pilot"), "episode grid shows fetched title");
Check(LibraryCatalog.EpisodeArtwork(enriched) == enriched.EpisodePoster && enriched.DetailOverview == enriched.EpisodeOverview, "episode artwork and overview take priority over show fallback");
using (var cachedFixture = new ArtworkFixture())
using (var cachedHttp = new HttpClient(cachedFixture))
{
    await SeriesMetadata.FetchAsync(artworkStore, Path.Combine(root, "automatic-artwork"), null, null, CancellationToken.None, cachedHttp);
    Check(cachedFixture.Requests.Count == 0, "recent metadata cached across startup and scans");
    await SeriesMetadata.FetchAsync(artworkStore, Path.Combine(root, "automatic-artwork"), null, null, CancellationToken.None, cachedHttp, true);
    Check(cachedFixture.Requests.Any(x => x.AbsolutePath.EndsWith("/episodes")) && !cachedFixture.Requests.Any(x => x.AbsolutePath.Contains("search")), "manual refresh fetches episodes using persisted provider ID");
}
var incompleteStore = new LibraryStore(Path.Combine(root, "incomplete-metadata"));
incompleteStore.Save(new("fallback", Path.Combine(root, "fallback.mkv"), "Example Show", "Show", 2020, "Example Show", 1, 99, Overview: "Show fallback"));
incompleteStore.Save(new("text-only", Path.Combine(root, "text-only.mkv"), "Example Show", "Show", 2020, "Example Show", 1, 1, Poster: localPoster));
using (var noImageHttp = new HttpClient(new ArtworkFixture(omitImages: true)))
    await SeriesMetadata.FetchAsync(incompleteStore, Path.Combine(root, "incomplete-metadata"), null, null, CancellationToken.None, noImageHttp);
var fallback = incompleteStore.All().Single(x => x.Id == "fallback");
Check(fallback.EpisodeOverview is null && fallback.DetailOverview == "Season one story.", "unknown episode keeps season overview as fallback");
var textOnly = incompleteStore.All().Single(x => x.Id == "text-only");
Check(textOnly.EpisodeTitle == "Pilot" && textOnly.EpisodePoster is null && LibraryCatalog.EpisodeArtwork(textOnly) == localPoster, "missing provider image still saves metadata and preserves local artwork");
var imageFailureStore = new LibraryStore(Path.Combine(root, "metadata-image-failure"));
imageFailureStore.Save(new("failure", Path.Combine(root, "failure.mkv"), "Example Show", "Show", 2020, "Example Show", 1, 1));
using (var failureHttp = new HttpClient(new ArtworkFixture(failImages: true)))
    await SeriesMetadata.FetchAsync(imageFailureStore, Path.Combine(root, "metadata-image-failure"), null, null, CancellationToken.None, failureHttp);
Check(imageFailureStore.All().Single().EpisodeOverview == "Episode one & its plot." && imageFailureStore.All().Single().MetadataFetchedAt == 0, "image failure retains fetched text and allows retry");
var tmdbStore = new LibraryStore(Path.Combine(root, "tmdb-episodes"));
tmdbStore.Save(new("tmdb1", Path.Combine(root, "tmdb1.mkv"), "Example Show", "Show", 2020, "Example Show", 1, 1));
tmdbStore.Save(new("tmdb2", Path.Combine(root, "tmdb2.mkv"), "Example Show", "Show", 2020, "Example Show", 1, 2, Overview: "TMDB show fallback"));
using (var tmdbFixture = new TmdbFixture())
using (var tmdbMetadata = new MetadataClient("fixture-token", tmdbFixture))
using (var unusedHttp = new HttpClient(new ArtworkFixture()))
{
    await SeriesMetadata.FetchAsync(tmdbStore, Path.Combine(root, "tmdb-episodes"), "fixture-token", null, CancellationToken.None, unusedHttp, metadata: tmdbMetadata);
    var tmdbEpisode = tmdbStore.All().Single(x => x.Id == "tmdb1");
    Check(tmdbEpisode.EpisodeTitle == "TMDB Pilot" && tmdbEpisode.SeasonOverview == "TMDB season plot" && tmdbEpisode.RuntimeMinutes == 42 && File.Exists(tmdbEpisode.EpisodePoster), "TMDB season response maps episode metadata and stills");
    var emptyEpisode = tmdbStore.All().Single(x => x.Id == "tmdb2");
    Check(emptyEpisode.EpisodePoster is null && emptyEpisode.RuntimeMinutes is null && emptyEpisode.DetailOverview == "TMDB season plot", "TMDB handles null images runtimes and empty episode overview");
    Check(!tmdbFixture.ImageReceivedToken, "TMDB image requests never contain the API token");
}
var file = new FileMediaSource(path);
Check(file.LocalPath == Path.GetFullPath(path) && !Wire.Serialize(file.Media).Contains(file.LocalPath, StringComparison.OrdinalIgnoreCase),
    "host retains a local playback path without exposing it in shared media");
await using var localBridge = new MediaBridge();
var localUrl = await localBridge.StartAsync(file);
using var http = new HttpClient();
var request = new HttpRequestMessage(HttpMethod.Get, localUrl); request.Headers.Range = new RangeHeaderValue(110, 543);
using var response = await http.SendAsync(request);
Check(response.StatusCode == HttpStatusCode.PartialContent && (await response.Content.ReadAsByteArrayAsync()).SequenceEqual(bytes[110..544]), "HTTP byte-range content and status");
Check((await http.GetAsync(new Uri(localUrl, "/bad/media"))).StatusCode == HttpStatusCode.NotFound, "bridge authorization token required");

using var host = new PeerTransport([]); using var guest = new PeerTransport([]);
// Signaling is serialized like the WebSocket connection; avoid native callback reentrancy.
var signals = System.Threading.Channels.Channel.CreateUnbounded<(PeerTransport Peer, string Type, string Data)>();
host.Signal += (t, d) => signals.Writer.TryWrite((guest, t, d));
guest.Signal += (t, d) => signals.Writer.TryWrite((host, t, d));
using var cts = new CancellationTokenSource(TimeSpan.FromSeconds(45));
var pump = Task.Run(async () => { await foreach (var x in signals.Reader.ReadAllAsync(cts.Token)) x.Peer.ReceiveSignal(x.Type, x.Data); });
host.ResolveMedia = id => id == file.Media.Id ? file : null;
host.StartOffer();
await Task.WhenAll(host.Ready, guest.Ready).WaitAsync(TimeSpan.FromSeconds(20));
Check(true, "native WebRTC peers connect");
await Task.WhenAll(host.ControlReady, guest.ControlReady).WaitAsync(TimeSpan.FromSeconds(10));
var directStop = new TaskCompletionSource<WireMessage>(TaskCreationOptions.RunContinuationsAsynchronously);
guest.ControlMessage += message => directStop.TrySetResult(message);
host.SendControl(new("playback", Data: Wire.Serialize(new PlaybackState(1, file.Media.Id, false, 0, Wire.Now))));
Check((await directStop.Task.WaitAsync(TimeSpan.FromSeconds(1))).Type == "playback", "separate native control channel delivers stop directly");
var remote = new RemoteMediaSource(guest, file.Media);
await using var remoteBridge = new MediaBridge(); var remoteUrl = await remoteBridge.StartAsync(remote);
var received = await http.GetByteArrayAsync(remoteUrl);
Check(received.SequenceEqual(bytes), "full encrypted peer transfer through HTTP bridge");
var seek = new HttpRequestMessage(HttpMethod.Get, remoteUrl); seek.Headers.Range = new RangeHeaderValue(bytes.Length - 101, null);
using var sought = await http.SendAsync(seek);
Check((await sought.Content.ReadAsByteArrayAsync()).SequenceEqual(bytes[^101..]), "remote seek to end of file");
bool denied = false;
try { await guest.ReadAsync("not-shared", 0, 32, CancellationToken.None); } catch (IOException) { denied = true; }
Check(denied, "unshared media denied by host");
var videoPath = Path.Combine(root, "BlackPearl Test.avi"); VideoFixture.Write(videoPath);
var videoSource = new FileMediaSource(videoPath);
host.ResolveMedia = id => id == file.Media.Id ? file : id == videoSource.Media.Id ? videoSource : null;
await using var videoBridge = new MediaBridge(); var videoUrl = await videoBridge.StartAsync(new RemoteMediaSource(guest, videoSource.Media));
Core.Initialize();
using (var vlc = new LibVLC("--vout=dummy", "--aout=dummy", "--no-video-title-show", "--quiet"))
using (var player = new MediaPlayer(vlc) { EnableHardwareDecoding = false })
using (var videoMedia = new Media(vlc, videoUrl))
{
    // Exercise the same AVI demux path used by room playback, including seeking
    // and replay through a remote peer rather than a direct local file.
    videoMedia.AddOption(":demux=avformat");
    player.Play(videoMedia);
    await Wait(() => player.Time > 1000, "LibVLC remote playback");
    Check(player.Length >= 11000, "LibVLC reads AVI duration through peer bridge");
    player.Time = 7000; await Wait(() => player.Time >= 6900, "LibVLC remote seeking");
    player.SetPause(true); await Task.Delay(350); var paused = player.Time; await Task.Delay(350);
    Check(Math.Abs(player.Time - paused) < 200, "LibVLC pause remains stable");
    player.SetPause(false); player.Time = player.Length - 500;
    await Wait(() => player.State == VLCState.Ended, "LibVLC remote fixture reaches end of media");
    player.Stop();
    Check(player.Play(), "LibVLC ended input restarts after Stop");
    await Wait(() => player.IsPlaying && player.Time > 300 && player.Time < 3000, "LibVLC replay decodes advancing frames from the beginning");
    player.Stop();
}
cts.Cancel(); try { await pump; } catch (OperationCanceledException) { }

var listener = new System.Net.Sockets.TcpListener(IPAddress.Loopback, 0); listener.Start(); var port = ((IPEndPoint)listener.LocalEndpoint).Port; listener.Stop();
var externalServer = Environment.GetEnvironmentVariable("BLACKPEARL_TEST_SERVER");
if (string.IsNullOrWhiteSpace(externalServer)) externalServer = null;
var serverUrl = externalServer ?? $"http://localhost:{port}";
var sdkPath = File.Exists(".tools/dotnet/dotnet.exe") ? Path.GetFullPath(".tools/dotnet/dotnet.exe") : Environment.GetEnvironmentVariable("DOTNET_HOST_PATH") ?? "dotnet";
var start = new ProcessStartInfo(sdkPath) { UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
start.Environment["BLACKPEARL_DATA"] = Path.Combine(root, "server-data");
start.ArgumentList.Add(Path.GetFullPath(Environment.GetEnvironmentVariable("BLACKPEARL_TEST_SERVER_DLL") ?? "src/BlackPearl.Server/bin/Release/net10.0/BlackPearl.Server.dll")); start.ArgumentList.Add("--urls"); start.ArgumentList.Add(serverUrl);
await GuestLibraryPeerFixture.RunIsolated(sdkPath, start.ArgumentList[0], root, videoPath, Check);
VoiceFixture.RunUnits(Check);
await VoiceFixture.RunIsolated(sdkPath, start.ArgumentList[0], root, Check);
await RoomServerFixture.Run(sdkPath, start.ArgumentList[0], Path.Combine(root, "room-server"), Check);
await TmdbRelayFixture.Run(sdkPath, start.ArgumentList[0], Path.Combine(root, "tmdb-relay"), Check);
await HostlessRoomFixture.Run(sdkPath, start.ArgumentList[0], Path.Combine(root, "hostless-rooms"), Check);
await PhoneRemoteFixture.Run(sdkPath, start.ArgumentList[0], Path.Combine(root, "phone-remote"), Check);
await ServerLogFixture.Run(sdkPath, start.ArgumentList[0], Path.Combine(root, "server-log"), Check);
using var server = externalServer is null ? Process.Start(start)! : null;
var stdout = server?.StandardOutput.ReadToEndAsync(); var stderr = server?.StandardError.ReadToEndAsync();
try
{
    for (int i = 0; i < 80; i++) { try { if ((await http.GetAsync(serverUrl + "/health")).IsSuccessStatusCode) break; } catch (HttpRequestException) { } await Task.Delay(100); }
    await using var roomHost = new RoomClient(); await using var roomGuest = new RoomClient();
    var hostMessages = new ConcurrentQueue<WireMessage>(); var guestMessages = new ConcurrentQueue<WireMessage>();
    roomHost.Message += hostMessages.Enqueue; roomGuest.Message += guestMessages.Enqueue;
    roomHost.HostedMedia = file;
    await roomHost.ConnectAsync(serverUrl, "Test Host"); await Wait(() => roomHost.Identity is not null, "room created");
    roomHost.Send(new("media", Data: Wire.Serialize(file.Media)));
    // The streamer keeps playback to itself for this part; by default everyone in the room controls it.
    roomHost.Send(new("controls", Number: 0));
    await roomGuest.ConnectAsync(serverUrl, "Test Guest", roomHost.Identity!.Room);
    Check(roomGuest.Identity is { Host: false } && roomGuest.Snapshot?.Media is null, "someone who just entered has no room state until the streamer's arrives");
    var earlyRejected = false;
    try { roomGuest.Send(new("playback", Data: Wire.Serialize(new PlaybackState(0, file.Media.Id, true, 1000, 0)))); }
    catch (IOException) { earlyRejected = true; }
    Check(earlyRejected, "room controls wait for the direct connection to the streamer");
    await Wait(() => roomGuest.Snapshot?.Media is not null, "the video reaches someone who entered with the invitation, with no approval");
    var roomSource = await roomGuest.GetSourceAsync(file.Media, CancellationToken.None);
    Check(roomSource is not ILocalMediaSource, "viewer playback cannot take the streamer's local file shortcut");
    Check((await roomSource.ReadAsync(900, 100, CancellationToken.None)).SequenceEqual(bytes[900..1000]), "signaled room serves the streamer's media");
    roomGuest.Send(new("playback", Data: Wire.Serialize(new PlaybackState(0, file.Media.Id, true, 1000, 0))));
    await Task.Delay(150); Check(!hostMessages.Any(x => x.Type == "playback"), "a viewer respects streamer-only controls");
    roomHost.Send(new("ready")); roomGuest.Send(new("ready"));
    await Wait(() => roomHost.Snapshot!.People.All(x => x.Ready), "all participants ready");
    roomHost.Send(new("playback", Data: Wire.Serialize(new PlaybackState(0, file.Media.Id, true, 2000, 0))));
    await Wait(() => guestMessages.Any(x => x.Type == "playback"), "host playback broadcast");
    var playback = Wire.Read<PlaybackState>(guestMessages.Last(x => x.Type == "playback").Data!);
    Check(playback.Revision > 0 && playback.AtUnixMs > 0 && playback.PositionMs == 2000, "host assigns playback revision and clock");
    Check(playback.AtUnixMs <= Wire.Now + 200, "playback starts with a 200 ms lead instead of the old 600 ms delay");
    roomGuest.Send(new("buffering"));
    await Wait(() => guestMessages.Any(x => x.Type == "notice"), "buffering pauses room");
    Check(!Wire.Read<PlaybackState>(guestMessages.Last(x => x.Type == "playback").Data!).Playing, "shared buffering state paused");
    roomGuest.Send(new("ready"));
    await Wait(() => Wire.Read<PlaybackState>(guestMessages.Last(x => x.Type == "playback").Data!).Playing, "automatic resume after buffering");
    roomHost.Send(new("queue", Data: Wire.Serialize(new[] { "Next movie", "Episode two" })));
    await Wait(() => roomHost.Snapshot?.Queue?.Length == 2 && roomGuest.Snapshot?.Queue?.Length == 2, "shared queue visible to host and admitted guests");
    roomGuest.Send(new("queue", Data: Wire.Serialize(new[] { "Unauthorized change" })));
    await Task.Delay(100); Check(roomHost.Snapshot!.Queue![0] == "Next movie", "guests cannot overwrite host queue");
    var subtitleText = "1\n00:00:00,000 --> 00:00:04,000\nBlackPearl subtitle test\n";
    await File.WriteAllTextAsync(Path.ChangeExtension(videoPath, ".srt"), subtitleText);
    roomHost.SetHostedFile(videoPath, "Video with subtitle");
    var hostedSource = await roomHost.GetSourceAsync(roomHost.HostedMedia!.Media, CancellationToken.None);
    var hostedBytes = await hostedSource.ReadAsync(0, 128, CancellationToken.None);
    var videoBytes = await File.ReadAllBytesAsync(videoPath);
    Check(hostedSource is ILocalMediaSource localVideo && localVideo.LocalPath == Path.GetFullPath(videoPath)
        && hostedBytes.SequenceEqual(videoBytes[..128]),
        "host video with subtitles supports direct playback and authorized peer reads");
    roomHost.Send(new("media", Data: Wire.Serialize(roomHost.HostedMedia!.Media)));
    await Wait(() => roomGuest.Snapshot?.Media?.Subtitles?.Length == 1, "external subtitle advertised without local path");
    var subtitleSource = await roomGuest.GetSourceAsync(roomGuest.Snapshot!.Media!.Subtitles![0], CancellationToken.None);
    Check(System.Text.Encoding.UTF8.GetString(await subtitleSource.ReadAsync(0, (int)subtitleSource.Media.Length, CancellationToken.None)) == subtitleText, "subtitle transferred over authorized peer channel");
    roomHost.Send(new("remove", Target: roomGuest.Identity.Peer));
    await Wait(() => roomHost.Snapshot!.People.All(x => x.Id != roomGuest.Identity.Peer), "guest removed");
    bool revoked = false; try { await roomSource.ReadAsync(100, 100, CancellationToken.None); } catch { revoked = true; }
    Check(revoked, "removal revokes existing media channel");
    // What a streamer chose for a room is remembered on its own computer and applies the next time it streams there.
    var roomSettings = new LibraryStore(Path.Combine(root, "room-settings"));
    var guestSettingsPath = Path.Combine(root, "guest-room-settings");
    var persistentHost = new RoomClient(roomSettings);
    await persistentHost.ConnectAsync(serverUrl, "Persistent Host", persistent: true, roomName: "Friday movie night");
    var savedIdentity = persistentHost.Identity!;
    Check(savedIdentity.HostKey?.Length == 64 && savedIdentity.Owner, "a room's creator receives a private key for it");
    Check(persistentHost.Snapshot?.SharedControls == true, "everyone controls playback unless the streamer turns that off");
    var rememberedMember = new RoomClient(new LibraryStore(guestSettingsPath));
    await rememberedMember.ConnectAsync(serverUrl, "Remembered Guest", savedIdentity.Room);
    await Wait(() => rememberedMember.DirectControlsReady.IsCompletedSuccessfully && rememberedMember.Snapshot?.Name == "Friday movie night", "a new member receives the room's name and state");
    persistentHost.Send(new("room-name", Text: "Anime night"));
    await Wait(() => rememberedMember.Snapshot?.Name == "Anime night", "the creator's rename reaches the connected member");
    persistentHost.Send(new("controls", Number: 0));
    await Wait(() => rememberedMember.Snapshot?.SharedControls == false, "the streamer keeps playback to itself");
    var memberKey = rememberedMember.Identity!.GuestKey;
    Check(memberKey?.Length == 64 && rememberedMember.Identity.HostKey is null, "a member receives a private key of its own");
    await rememberedMember.DisposeAsync();
    await persistentHost.DisposeAsync();
    await Task.Delay(350);
    await using (var reopened = new RoomClient(roomSettings))
    {
        await reopened.ConnectAsync(serverUrl, "Persistent Host", savedIdentity.Room, savedIdentity.HostKey);
        Check(reopened.Identity is { Host: true, Owner: true } && reopened.Identity.Room == savedIdentity.Room, "the creator re-enters an empty room with the same invitation and holds the streaming role");
        Check(reopened.Snapshot?.SharedControls == false, "a streamer's choice about shared playback is restored when it returns");
        // Entering completes on the welcome; the room service sends the saved name in the snapshot right after it.
        await Wait(() => reopened.Snapshot?.Name == "Anime night", "the room name survives everyone leaving");
        await using (var returning = new RoomClient(new LibraryStore(guestSettingsPath)))
        {
            await returning.ConnectAsync(serverUrl, "Renamed Guest", savedIdentity.Room);
            await returning.DirectControlsReady.WaitAsync(TimeSpan.FromSeconds(15));
            Check(returning.Identity!.GuestKey == memberKey, "a returning member keeps its key");
            await Wait(() => reopened.Members.Length == 2 && reopened.Members.Any(m => m.Name == "Renamed Guest"), "the member list follows a member's new name instead of listing them twice");
        }
        reopened.Send(new("controls", Number: 1));
        await Wait(() => reopened.Snapshot?.SharedControls == true, "shared playback turned back on");
    }
    await Task.Delay(350);
    await using (var hostAgain = new RoomClient(roomSettings))
    {
        await hostAgain.ConnectAsync(serverUrl, "Persistent Host", savedIdentity.Room, savedIdentity.HostKey);
        Check(hostAgain.Snapshot?.SharedControls == true, "the latest choice about shared playback is the one remembered");
    }
    await using var wrongInvitation = new RoomClient();
    var errors = new ConcurrentQueue<WireMessage>(); wrongInvitation.Message += errors.Enqueue;
        bool rejected = false;
        try { await wrongInvitation.ConnectAsync(serverUrl, "Unknown Guest", "NOT-A-ROOM"); } catch (IOException) { rejected = true; }
        Check(rejected, "unknown invitations rejected");
}
finally { if (server is not null) { if (!server.HasExited) server.Kill(true); await server.WaitForExitAsync(); } }
await PlaybackDiagnostics.FlushAsync();
using var diagnosticStream = new FileStream(Path.Combine(PlaybackDiagnostics.DirectoryPath!, "diagnostics.jsonl"), FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
using var diagnosticReader = new StreamReader(diagnosticStream);
var diagnosticText = await diagnosticReader.ReadToEndAsync();
Check(new[] { "room-connect", "transport-state", "peer-handshake", "peer-departed" }.All(kind => diagnosticText.Contains("\"kind\":\"" + kind + "\"")),
    "real room connections record setup, native transport, handshake and departure events");
Check(new[] { "hostKey", "guestKey", "password", "sdp", "localPath" }.All(key => !diagnosticText.Contains("\"" + key + "\":", StringComparison.OrdinalIgnoreCase)),
    "connection diagnostics omit credential, raw signaling and local media path fields");
Console.WriteLine($"{passed} checks passed.");

async Task Wait(Func<bool> condition, string name)
{
    var until = DateTime.UtcNow.AddSeconds(20);
    while (!condition()) { if (DateTime.UtcNow > until) throw new Exception("Timeout: " + name); await Task.Delay(50); }
    Check(true, name);
}
