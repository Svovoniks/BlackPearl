using System.Diagnostics;
using System.IO;
using BlackPearl.Core;
using BlackPearl.Desktop;

// What BlackPearl Mobile does with the library (PhoneLibrary.cs), the part the app and the phone host share, through a
// local room server with a stand-in phone (tests/BlackPearl.Smoke/FakePhone.cs). Continue on PC ends the phone's stream
// before the PC confirms: a phone still reading video got the confirmation late, and stayed on its player.
static class PhoneLibraryChecks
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
        start.ArgumentList.Add("--urls"); start.ArgumentList.Add(url); start.Environment["BLACKPEARL_DATA"] = Path.Combine(directory, "phone-server");
        using var server = Process.Start(start)!; server.BeginOutputReadLine(); server.BeginErrorReadLine();
        try
        {
            using (var http = new System.Net.Http.HttpClient())
                for (var attempt = 0; ; attempt++)
                {
                    try { using var response = await http.GetAsync(url + "/health"); if (response.IsSuccessStatusCode) break; } catch (System.Net.Http.HttpRequestException) { }
                    if (attempt >= 200) throw new IOException("Phone library check server did not start"); await Task.Delay(50);
                }

            var data = Path.Combine(directory, "phone-library");
            Directory.CreateDirectory(data);
            var path = Path.Combine(data, "Night Signal (2024).mkv");
            var bytes = Enumerable.Range(0, 3_000_000).Select(i => (byte)(i * 7 % 253)).ToArray();
            File.WriteAllBytes(path, bytes);
            var store = new LibraryStore(data);
            // Its picture's size as the library read it from the file's header; the file here is no video at all.
            store.Save(new MediaItem("night-signal", path, "Night Signal", "Movie", 2024, FileVideoWidth: 1920, FileVideoHeight: 800));
            // A show of three episodes, and a queue that holds one of them twice and a video the library no longer has.
            foreach (var episode in new[] { 1, 2, 3 })
            {
                var file = Path.Combine(data, $"Harbor Lights S01E0{episode}.mkv");
                File.WriteAllBytes(file, bytes.AsSpan(0, 1000).ToArray());
                store.Save(new MediaItem($"harbor-{episode}", file, "Harbor Lights", "Show", 2023, "Harbor Lights", 1, episode));
            }
            var queued = new SavedQueue("evening", "Evening", ["harbor-3", "gone-video", "night-signal", "harbor-1", "harbor-3"]);
            store.Setting("queues", Wire.Serialize(new[] { queued }));
            store.Setting("activeQueue", "evening");
            store.Setting("queuePosition", "-1");
            store.Setting("watched:harbor-3", "true");
            var paired = new PairedPhone(PhoneRemoteProtocol.NewHex(16), "Check phone", PhoneRemoteProtocol.NewHex(32), Wire.Now, Wire.Now);
            var display = new PairedPhone(PhoneRemoteProtocol.NewHex(16), "Check TV", PhoneRemoteProtocol.NewHex(32), Wire.Now, Wire.Now, Television: true);
            new LibraryPhoneStore(store).Save([paired, display]);
            var dual = await DualAudioVideo(data);
            store.Save(new MediaItem("dual-audio", dual, "Dual Audio", "Movie", 2025));
            store.Save(new MediaItem("untagged-audio", UntaggedCopy(dual), "Untagged Audio", "Movie", 2025));
            store.Save(new MediaItem("small-xvid", await SmallXvid(data), "Small XviD", "Movie", 2007));
            store.Save(new MediaItem("subtitled", await SubtitledVideo(data), "Subtitled", "Movie", 2026));
            IReadOnlyList<MediaItem> items = store.All();
            var hostKey = PersistentRooms.NewKey();

            using var remote = new PhoneRemoteHost(new PhoneRemoteOptions
            {
                Server = url, HostKey = hostKey, PcName = "Check PC", AppVersion = "0.0.0-check", Store = new LibraryPhoneStore(store), Features = PhoneLibrary.Features,
                Lan = new PhoneLanOptions { LoopbackOnly = true }, TvUpdateDirectory = null,
            });
            var dispatcher = System.Windows.Threading.Dispatcher.CurrentDispatcher;
            var plays = 0;
            var library = new PhoneLibrary(store, () => remote, action => dispatcher.BeginInvoke(action), CancellationToken.None)
            {
                Items = () => items, WasWatched = _ => false, SetWatched = (_, _) => { }, MarkWatched = (_, _, _, _) => { },
                Play = (_, _) => { plays++; return Task.FromResult(true); },
            };
            library.Attach(remote);
            remote.CurrentState = () => new RemoteState(false);
            remote.Start();
            for (var waited = 0; !remote.ServerReady && waited < 15000; waited += 50) await Task.Delay(50);
            Check(remote.ServerReady, "the PC connects to the local room server for phones");

            await using var phone = await FakePhone.Connect(url, remote.PcId, paired.Id, paired.Secret);
            Check(await phone.Opened() && await phone.MediaOpened(), "the stand-in phone links to the PC");
            phone.Send(new { type = "hello", protocol = 1, app = "check", device = "Check phone" });
            Check(await phone.Next("welcome", 10000) is not null, "the PC welcomes the phone");

            phone.Send(new { type = "watch", request = 1, id = "night-signal", quality = StreamQuality.OriginalId, network = "home" });
            var stream = await phone.Next("stream", 15000);
            Check(stream is { } s && s.GetProperty("resource").GetString() == "file/night-signal", "the phone starts watching the video");
            Check(stream is { } sized && sized.GetProperty("width").GetInt32() == 1920 && sized.GetProperty("height").GetInt32() == 800,
                "the answer says how large the file's picture is, as the library read it");
            var allowed = stream?.GetProperty("qualities").EnumerateArray().Select(q => q.GetString()).ToArray() ?? [];
            Check(Ffmpeg.Find() is null ? allowed.SequenceEqual([StreamQuality.OriginalId]) : allowed.SequenceEqual([StreamQuality.OriginalId, "1080p", "720p", "480p"]),
                $"the qualities a file allows go by the size the library read, without reading the file again ({string.Join(", ", allowed)})");
            var read = await phone.Read("file/night-signal", 1000, 50000);
            Check(read.Error is null && read.Bytes.AsSpan().SequenceEqual(bytes.AsSpan(1000, 50000)), "the phone reads the video");

            // Queues: the list, a queue's videos with their places, a show's episodes, and stepping through a queue.
            phone.Send(new { type = "queues", request = 10 });
            var queues = await phone.Next("queues", 10000);
            var listed = queues?.GetProperty("queues").EnumerateArray().ToArray() ?? [];
            Check(listed.Length == 1 && listed[0].GetProperty("name").GetString() == "Evening" && listed[0].GetProperty("count").GetInt32() == 4 &&
                listed[0].GetProperty("active").GetBoolean(), "the phone lists the PC's queues, counting the videos the library still has");
            Check(listed.Length == 1 && listed[0].GetProperty("upNext").GetInt32() == 2, "a queue's Play continues at its first unwatched video, as on the PC");
            phone.Send(new { type = "browse", request = 11, queue = "evening" });
            var page = await phone.Next("page", 10000);
            var entries = page?.GetProperty("entries").EnumerateArray().Select(e => (e.GetProperty("id").GetString(), e.GetProperty("index").GetInt32())).ToArray() ?? [];
            Check(entries.SequenceEqual([("harbor-3", 0), ("night-signal", 2), ("harbor-1", 3), ("harbor-3", 4)]) && page?.GetProperty("location").GetString() == "Evening",
                "a queue's page lists its videos in order with their places, skipping one the library lost");
            phone.Send(new { type = "browse", request = 12, episodesOf = "harbor-2" });
            page = await phone.Next("page", 10000);
            Check(page?.GetProperty("entries").EnumerateArray().Select(e => e.GetProperty("id").GetString()).SequenceEqual(["harbor-1", "harbor-2", "harbor-3"]) == true,
                "a show's episodes are listed for a video of it");
            // A show's card is watched once all its episodes are, as the PC's own card, though its card stands on one episode.
            async Task<bool?> ShowWatched(long request)
            {
                phone.Send(new { type = "browse", request, category = 2 });
                var shows = await phone.Next("page", 10000);
                return shows?.GetProperty("entries").EnumerateArray().Where(e => e.GetProperty("level").GetString() == "series")
                    .Select(e => (bool?)e.GetProperty("watched").GetBoolean()).SingleOrDefault();
            }
            Check(await ShowWatched(21) == false, "a show with episodes left isn't marked watched for the phone");
            store.SetSettings([KeyValuePair.Create("watched:harbor-1", "true"), KeyValuePair.Create("watched:harbor-2", "true")]);
            Check(await ShowWatched(22) == true, "a show whose episodes are all watched is marked watched for the phone, as on the PC");
            phone.Send(new { type = "browse", request = 23, parentId = "harbor-2" });
            var seasons = (await phone.Next("page", 10000))?.GetProperty("entries").EnumerateArray().ToArray() ?? [];
            Check(seasons.Length == 1 && seasons[0].GetProperty("level").GetString() == "season" && seasons[0].GetProperty("watched").GetBoolean(),
                "a season whose episodes are all watched is marked watched for the phone");
            store.SetSettings([KeyValuePair.Create("watched:harbor-1", "false"), KeyValuePair.Create("watched:harbor-2", "false")]);
            // A queue named at absurd length still lists its videos: phones are sent the first 120 characters of a name.
            store.Setting("queues", Wire.Serialize(new[] { queued, new SavedQueue("long", new string('x', 70000), ["harbor-1"]) }));
            phone.Send(new { type = "browse", request = 20, queue = "long" });
            page = await phone.Next("page", 10000);
            Check(page?.GetProperty("entries").GetArrayLength() == 1 && page?.GetProperty("location").GetString()?.Length == 120,
                "a queue with a very long name still lists its videos, under the first 120 characters of its name");
            phone.Send(new { type = "watch", request = 13, id = "harbor-1", quality = StreamQuality.OriginalId, network = "home", queue = "evening", queueIndex = 3 });
            var inQueue = await phone.Next("stream", 15000);
            string? Step(System.Text.Json.JsonElement? answer, string name, string field = "id") =>
                answer is { } a && a.GetProperty(name).ValueKind == System.Text.Json.JsonValueKind.Object ? a.GetProperty(name).GetProperty(field).ToString() : null;
            Check(Step(inQueue, "previous") == "night-signal" && Step(inQueue, "previous", "queueIndex") == "2" && Step(inQueue, "next") == "harbor-3" &&
                Step(inQueue, "next", "queueIndex") == "4" && Step(inQueue, "first") is null, "a video played from a queue steps to the queue's videos around it");
            Check(Step(inQueue, "queue", "index") == "3" && Step(inQueue, "queue", "name") == "Evening", "the answer says which queue and place the phone plays");
            phone.Send(new { type = "watch", request = 14, id = "harbor-3", quality = StreamQuality.OriginalId, network = "home", queue = "evening", queueIndex = 4 });
            var last = await phone.Next("stream", 15000);
            Check(Step(last, "next") is null && Step(last, "first", "queueIndex") == "0", "after a queue's last video, Loop all starts it again from its first");
            phone.Send(new { type = "watch", request = 15, id = "harbor-2", quality = StreamQuality.OriginalId, network = "home", queue = "evening", queueIndex = 0 });
            var outside = await phone.Next("stream", 15000);
            Check(Step(outside, "previous") == "harbor-1" && Step(outside, "next") == "harbor-3" && Step(outside, "queue", "index") is null,
                "a video that isn't in the queue named steps through its show instead");
            // Play on the PC from a queue while BlackPearl is closed: BlackPearl opens on the queue, at the video's place.
            var (handed, place) = library.QueuePlace("evening", 3, "harbor-1");
            if (handed is not null) library.SaveQueueHandOver(handed, place);
            Check(store.Setting("activeQueue") == "evening" && store.Setting("queuePosition") == "2" &&
                store.Setting("queue") == Wire.Serialize(new[] { "harbor-3", "night-signal", "harbor-1", "harbor-3" }), "a queue handed to the PC is saved as its player's queue at the video's place");
            library.SaveNoQueueHandOver();
            Check(store.Setting("queuePosition") == "-1", "a video handed to the PC outside a queue plays on its own, not from the queue it was last in");
            await ConvertedSound(store, phone, data);
            await ConvertAnyway(phone, data);
            await TelevisionVideo(remote, display);
            await ConvertedSubtitles(store, phone);
            phone.Send(new { type = "watch", request = 16, id = "night-signal", quality = StreamQuality.OriginalId, network = "home" });
            await phone.Next("stream", 15000);

            // A show in two releases: the phone lists its versions, picks one, and its season lists and plays that one.
            foreach (var (release, number) in new[] { ("Color", 1), ("Color", 2), ("BW", 1), ("BW", 2) })
            {
                var folder = Path.Combine(data, "Tide Line " + release); Directory.CreateDirectory(folder);
                var file = Path.Combine(folder, $"Tide Line S01E0{number}.mkv");
                File.WriteAllBytes(file, bytes.AsSpan(0, 1000).ToArray());
                store.Save(new MediaItem($"tide-{release.ToLowerInvariant()}-{number}", file, "Tide Line", "Show", 2022, "Tide Line", 1, number));
            }
            items = store.All();
            async Task<string?[]> Season(long request)
            {
                phone.Send(new { type = "browse", request, parentId = "tide-color-1", season = 1 });
                return (await phone.Next("page", 10000))?.GetProperty("entries").EnumerateArray().Select(e => e.GetProperty("id").GetString() + " " + e.GetProperty("caption").GetString()).ToArray() ?? [];
            }
            async Task<(string?[] Names, string? Chosen)> Versions(long request, int? season = null)
            {
                phone.Send(new { type = "versions", request, id = "tide-bw-2", season });
                var answer = await phone.Next("versions", 10000);
                return answer is { } a ? (a.GetProperty("versions").EnumerateArray().Select(v => v.GetString()).ToArray(),
                    a.GetProperty("chosen").ValueKind == System.Text.Json.JsonValueKind.String ? a.GetProperty("chosen").GetString() : null) : ([], null);
            }
            var before = await Season(60);
            Check(before.Length == 2 && before[0]!.StartsWith("tide-bw-1 ") && before[1]!.StartsWith("tide-bw-2 ") && before.All(e => e!.EndsWith(" · BW · 2 versions")),
                "a season in two releases lists one of each episode, named by its release: " + string.Join(", ", before));
            var offered = await Versions(61);
            Check(offered.Names.SequenceEqual(["BW", "Color"]) && offered.Chosen == "BW", $"the phone is told the show's versions and the one its seasons list ({string.Join(", ", offered.Names)}; {offered.Chosen})");
            Check((await Versions(62, 1)).Names.Length == 2 && (await Versions(63, 2)).Names.Length == 0, "a season's versions are those of its own episodes");
            phone.Send(new { type = "versions", request = 64, id = "harbor-1" });
            Check(await phone.Next("versions", 10000) is { } single && single.GetProperty("versions").GetArrayLength() == 0, "a show with one file of each episode offers no versions");
            phone.Send(new { type = "choose-version", request = 65, id = "tide-bw-1", version = "color" });
            Check(await phone.Next("done", 10000) is { } chose && chose.GetProperty("request").GetInt64() == 65 &&
                store.Setting("version:" + LibraryIdentity.ShowKey(items.First(x => x.Id == "tide-bw-1"))) == "Color", "the phone chooses a version, saved as the PC's own Version pills save it");
            var after = await Season(66);
            Check(after.Length == 2 && after[0]!.StartsWith("tide-color-1 ") && after[1]!.StartsWith("tide-color-2 ") && (await Versions(67)).Chosen == "Color",
                "the season then lists the chosen version: " + string.Join(", ", after));
            phone.Send(new { type = "watch", request = 68, id = "tide-color-1", quality = StreamQuality.OriginalId, network = "home" });
            Check(Step(await phone.Next("stream", 15000), "next") == "tide-color-2", "Next goes on in the chosen version");
            phone.Send(new { type = "choose-version", request = 69, id = "tide-bw-1", version = "Sepia" });
            Check(await phone.Next("error", 10000) is { } refused && refused.GetProperty("code").GetString() == "gone" && store.Setting("version:" + LibraryIdentity.ShowKey(items.First(x => x.Id == "tide-bw-1"))) == "Color",
                "a version the show doesn't have is refused");
            phone.Send(new { type = "stream-stop" });
            // A third copy of an episode, on a drive that is offline: the phone names the releases as the PC does, against
            // every copy, so a season lists what the PC's own list does.
            var backup = Path.Combine(data, "Backup", "Tide Line Color", "Tide Line S01E01.mkv");
            items = [.. store.All(), new MediaItem("tide-backup-1", backup, "Tide Line", "Show", 2022, "Tide Line", 1, 1, Available: false)];
            var pc = LibraryCatalog.Browse(items.Where(x => x.Series == "Tide Line"), LibraryIdentity.ShowKey(items.First(x => x.Id == "tide-bw-1")), "Show", 1, preferVersion: "Color")
                .Select(card => card.Media.Id).ToArray();
            var offline = await Season(70);
            var names = (await Versions(71)).Names;
            Check(offline.Select(e => e!.Split(' ')[0]).SequenceEqual(pc) && pc.SequenceEqual(["tide-bw-1", "tide-color-2"]),
                $"with a copy offline, the phone's season lists what the PC's does ({string.Join(", ", pc)}; offered {string.Join(", ", names)})");
            items = store.All();

            // Continue on PC: the PC plays it, and the phone's stream has ended by the time the phone hears so.
            phone.Send(new { type = "play", request = 2, id = "night-signal", positionMs = 60000 });
            var done = await phone.Next("done", 10000);
            Check(done is { } d && d.GetProperty("request").GetInt64() == 2 && plays == 1, "Continue on PC plays the video on the PC and confirms it");
            Check((await phone.Read("file/night-signal", 0, 1000)).Error == "gone", "the phone's stream has ended once the PC confirms Continue on PC");
            await Restarts(url, store, data, paired);
            Console.WriteLine($"{passed} phone library checks passed.");
        }
        finally { if (!server.HasExited) server.Kill(true); await server.WaitForExitAsync(); }
    }

    // A PC whose library loads after its phone remote starts, as the window's does, and a library in another process: the
    // phone host handing over to the app, which knows none of the host's picture tokens.
    static async Task Restarts(string url, LibraryStore store, string data, PairedPhone paired)
    {
        var poster = Path.Combine(data, "Paper Moon poster.png");
        // A 1x1 PNG.
        File.WriteAllBytes(poster, Convert.FromBase64String("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg=="));
        var film = Path.Combine(data, "Paper Moon (1973).mkv");
        File.WriteAllBytes(film, new byte[1000]);
        IReadOnlyList<MediaItem> loaded = [new MediaItem("paper-moon", film, "Paper Moon", "Movie", 1973, Poster: poster)];
        IReadOnlyList<MediaItem> items = [];
        var ready = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using var remote = new PhoneRemoteHost(new PhoneRemoteOptions
        {
            Server = url, HostKey = PersistentRooms.NewKey(), PcName = "Restarting PC", AppVersion = "0.0.0-check", Store = new LibraryPhoneStore(store), Features = PhoneLibrary.Features,
        });
        var dispatcher = System.Windows.Threading.Dispatcher.CurrentDispatcher;
        PhoneLibrary Library() => new(store, () => remote, action => dispatcher.BeginInvoke(action), CancellationToken.None)
        {
            Items = () => items, WasWatched = _ => false, SetWatched = (_, _) => { }, MarkWatched = (_, _, _, _) => { }, Play = (_, _) => Task.FromResult(true), Ready = ready.Task,
        };
        var first = Library();
        first.ReadyWait = TimeSpan.FromSeconds(1);
        first.Attach(remote);
        remote.CurrentState = () => new RemoteState(false);
        remote.Start();
        for (var waited = 0; !remote.ServerReady && waited < 15000; waited += 50) await Task.Delay(50);
        await using var phone = await FakePhone.Connect(url, remote.PcId, paired.Id, paired.Secret);
        Check(await phone.Opened() && await phone.MediaOpened(), "the stand-in phone links to a PC that is still loading its library");
        phone.Send(new { type = "hello", protocol = 1, app = "check", device = "Check phone" });
        await phone.Next("welcome", 10000);
        // Past the wait, a library request is told the library is loading; any other request (every one reaches the
        // library, and listen is answered by the PC's sound) gets no such answer.
        phone.Send(new { type = "listen", request = 38, on = true });
        phone.Send(new { type = "browse", request = 39, category = 1 });
        var loading = await phone.Next("error", 5000);
        Check(loading is { } l && l.GetProperty("request").GetInt64() == 39 && l.GetProperty("code").GetString() == "loading",
            "a library request the PC's library takes too long for is answered that it is loading");
        Check(await phone.Next("error", 2000) is null, "a request that isn't the library's, such as listen, isn't answered that the library is loading");
        first.ReadyWait = TimeSpan.FromSeconds(15);
        phone.Send(new { type = "browse", request = 40, category = 1 });
        Check(await phone.Next("page", 1500) is null, "a library request waits while the PC's library loads, rather than listing an empty one");
        items = loaded; ready.SetResult();
        var page = await phone.Next("page", 10000);
        var token = page?.GetProperty("entries")[0].GetProperty("artwork").GetString();
        Check(page?.GetProperty("total").GetInt32() == 1 && token is not null, "once the library has loaded, the waiting request is answered from it");
        // The app takes over from the phone host: a new process, which handed out none of the tokens the phone holds.
        Library().Attach(remote);
        var picture = await phone.Read($"art/{token}/200", 0, 65536);
        Check(picture.Error is null && picture.Length > 0, "a picture named by another process's token is still found");
    }

    // A 720p film worth converting, with a silent Japanese track (the file's default) and an English one that sounds.
    static async Task<string> DualAudioVideo(string data)
    {
        var path = Path.Combine(data, "Dual Audio (2025).mkv");
        var (made, errors) = await RunFfmpeg(["-hide_banner", "-nostdin", "-y", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=24,format=yuv420p", "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo", "-f", "lavfi", "-i", "sine=frequency=1000:sample_rate=48000",
            "-t", "12", "-map", "0:v", "-map", "1:a", "-map", "2:a", "-c:v", "libx264", "-preset", "ultrafast", "-b:v", "5M", "-maxrate", "5M", "-bufsize", "10M", "-g", "48", "-c:a", "aac",
            "-metadata:s:a:0", "language=jpn", "-metadata:s:a:1", "language=eng", "-metadata:s:a:1", "title=English", "-disposition:a:0", "default", "-disposition:a:1", "0", path]);
        Check(made == 0 && File.Exists(path), "a sample film with two audio tracks is made" + (made == 0 ? "" : ": " + errors));
        return path;
    }

    // The same film with its Japanese track's language taken out (an EBML Void of the same length in its place), as
    // muxers leave a track whose language they don't know. ffmpeg then calls it English.
    static string UntaggedCopy(string tagged)
    {
        var bytes = File.ReadAllBytes(tagged);
        byte[] language = [0x22, 0xB5, 0x9C, 0x83, (byte)'j', (byte)'p', (byte)'n'];
        var at = bytes.AsSpan(0, Math.Min(bytes.Length, 1 << 16)).IndexOf(language);
        Check(at > 0, "the sample film's Japanese track names its language");
        byte[] blank = [0xEC, 0x85, 0, 0, 0, 0, 0];
        blank.CopyTo(bytes, at);
        var path = Path.Combine(Path.GetDirectoryName(tagged)!, "Untagged Audio (2025).mkv");
        File.WriteAllBytes(path, bytes);
        return path;
    }

    static async Task TelevisionVideo(PhoneRemoteHost remote, PairedPhone display)
    {
        var address = $"http://127.0.0.1:{remote.Lan!.Port}";
        await using var tv = await FakePhone.Connect(address, remote.PcId, display.Id, display.Secret, television: true);
        Check(await tv.Opened() && await tv.MediaOpened(), "a paired TV connects over the local listener");
        tv.Send(new { type = "hello", protocol = 1 });
        Check(await tv.Next("welcome") != null, "the TV is welcomed");
        foreach (var quality in new[] { "auto", "720p", StreamQuality.OriginalId })
        {
            tv.Send(new { type = "watch", request = 90, id = "small-xvid", quality, network = "home" });
            var answer = await tv.Next("stream", 60000);
            Check(answer?.GetProperty("kind").GetString() == "hls", $"a TV receives converted video for {quality}, even for a small file");
            var resource = "stream/" + answer!.Value.GetProperty("streamId").GetString() + "/0";
            var read = await tv.Read(resource, 0, 188);
            for (var retries = 0; read.Error != null && retries < 60; retries++)
            {
                await Task.Delay(500);
                read = await tv.Read(resource, 0, 188);
            }
            Check(read.Error == null && read.Bytes.Length == 188, $"the TV reads converted {quality} video");
        }
        tv.Send(new { type = "watch", request = 91, id = "night-signal", quality = "auto", network = "home" });
        Check(await tv.Next("error", 60000) is { } error && error.GetProperty("code").GetString() == "conversion",
            "an unreadable video gives the TV a conversion error instead of an inaccessible file");
        tv.Send(new { type = "stream-stop" });
    }

    // An old DVD-sized XviD AVI with B-frames, at a bitrate below what a 480p conversion takes.
    static async Task<string> SmallXvid(string data)
    {
        var path = Path.Combine(data, "Small XviD (2007).avi");
        var (made, errors) = await RunFfmpeg(["-hide_banner", "-nostdin", "-y", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=640x480:rate=25", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000",
            "-t", "8", "-c:v", "mpeg4", "-vtag", "XVID", "-bf", "2", "-b:v", "400k", "-c:a", "libmp3lame", "-b:a", "96k", "-ac", "1", path]);
        Check(made == 0 && File.Exists(path), "a small XviD sample is made" + (made == 0 ? "" : ": " + errors));
        return path;
    }

    // A file already smaller than the quality asked for plays as it is, and says it can be converted anyway; asked so,
    // the PC converts it, for a phone that can't play the file itself.
    static async Task ConvertAnyway(FakePhone phone, string data)
    {
        // The picture's rate: a file worth converting gets the quality's; one converted anyway no more than the file
        // takes, and never so little that it turns to blocks. NVIDIA's encoder and x264 stop below the rate on their
        // own, so the size of the pieces below only shows this where the PC's encoder aims at the rate.
        var q480 = StreamQuality.Find("480p")!;
        Check(PhoneLibrary.ConvertedKbps(new(q480, 480, 3000, 1400)) == 1400 && PhoneLibrary.ConvertedKbps(new(q480, 480, 496, 1400)) == 496 &&
            PhoneLibrary.ConvertedKbps(new(q480, 480, 120, 1400)) == 300, "a conversion asked for anyway takes no more than the file does, and at least 300 kbps");
        phone.Send(new { type = "watch", request = 36, id = "small-xvid", quality = "480p", network = "away" });
        var declined = await phone.Next("stream", 60000);
        Check(declined?.GetProperty("kind").GetString() == "file" && declined?.GetProperty("convertible").GetBoolean() == true &&
            declined?.GetProperty("note").GetString()?.Contains("already smaller") == true,
            "a file already smaller than 480p plays as it is, and the answer says it can be converted anyway");
        phone.Send(new { type = "watch", request = 37, id = "small-xvid", quality = "480p", network = "away", convertAnyway = true });
        var converted = await phone.Next("stream", 60000);
        Check(converted?.GetProperty("kind").GetString() == "hls" && converted?.GetProperty("quality").GetString() == "480p" && converted?.GetProperty("audioTrack").GetInt32() == 0,
            "asked to convert anyway, the PC converts a file already smaller than 480p, with its sound");
        // Its pieces, together no larger than the file by more than the AAC sound adds: the quality's own rate would
        // have made it several times the file's size.
        long total = 0; string? error = null;
        for (var index = 0; index < converted?.GetProperty("segments").GetInt32(); index++)
        {
            var resource = "stream/" + converted?.GetProperty("streamId").GetString() + "/" + index;
            for (var tries = 0; tries < 60; tries++)
            {
                var read = await phone.Read(resource, 0, 188);
                error = read.Error;
                if (read.Error is null) { total += read.Length; break; }
                await Task.Delay(500);
            }
        }
        var file = new FileInfo(Path.Combine(data, "Small XviD (2007).avi")).Length;
        Check(error is null && total > 0 && total < file * 1.5, $"the forced conversion's pieces are read, and take about what the file does ({total} bytes for a {file}-byte file{(error is null ? "" : ", " + error)})");
        phone.Send(new { type = "watch", request = 38, id = "small-xvid", quality = StreamQuality.OriginalId, network = "home" });
        var original = await phone.Next("stream", 15000);
        Check(original?.GetProperty("kind").GetString() == "file" && original?.GetProperty("convertible").GetBoolean() == false,
            "the original file asked for is not offered as convertible");
        // The library hasn't read this file's picture: ffmpeg reads it for the answer, as before.
        Check(original is { } probed && probed.GetProperty("width").ValueKind == System.Text.Json.JsonValueKind.Number && probed.GetProperty("width").GetInt32() > 0 && probed.GetProperty("height").GetInt32() > 0,
            "a file whose picture the library hasn't read has its size read for the answer");
    }

    // A 720p film with English SubRip subtitles (one line from 2 to 4 seconds), and a Japanese ASS track whose file
    // brings its own font. (ffmpeg can't make picture subtitles from text; drawing those in is the rooms' own.)
    static async Task<string> SubtitledVideo(string data)
    {
        var srt = Path.Combine(data, "subtitled.srt");
        File.WriteAllText(srt, "1\n00:00:02,000 --> 00:00:04,000\nHello from the PC\n");
        var ass = Path.Combine(data, "subtitled.ass");
        File.WriteAllText(ass, "[Script Info]\nScriptType: v4.00+\nPlayResX: 1280\nPlayResY: 720\n\n[V4+ Styles]\n" +
            "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n" +
            "Style: Default,Arial,48,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1\n\n[Events]\n" +
            "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\nDialogue: 0,0:00:01.00,0:00:05.00,Default,,0,0,0,,{\\pos(640,100)}Sign\n");
        var font = Path.Combine(Environment.GetFolderPath(Environment.SpecialFolder.Fonts), "arial.ttf");
        var path = Path.Combine(data, "Subtitled (2026).mkv");
        var (made, errors) = await RunFfmpeg(["-hide_banner", "-nostdin", "-y", "-loglevel", "error",
            "-f", "lavfi", "-i", "testsrc2=size=1280x720:rate=24,format=yuv420p", "-f", "lavfi", "-i", "sine=frequency=440:sample_rate=48000", "-i", srt, "-i", ass,
            "-t", "8", "-map", "0:v", "-map", "1:a", "-map", "2:s", "-map", "3:s", "-c:v", "libx264", "-preset", "ultrafast", "-b:v", "5M", "-maxrate", "5M", "-bufsize", "10M", "-g", "48",
            "-c:a", "aac", "-c:s:0", "srt", "-c:s:1", "ass", "-attach", font, "-metadata:s:t", "mimetype=application/x-truetype-font",
            "-metadata:s:s:0", "language=eng", "-metadata:s:s:0", "title=Full", "-metadata:s:s:1", "language=jpn",
            "-disposition:s:0", "0", "-disposition:s:1", "0", path]);
        Check(made == 0 && File.Exists(path), "a sample film with text and styled subtitles is made" + (made == 0 ? "" : ": " + errors));
        return path;
    }

    // A conversion for the phone lists the file's subtitles: text goes as a file the phone draws, timed from the start of
    // the video; pictures, and styled subtitles with fonts of their own, are drawn into the picture by the PC.
    static async Task ConvertedSubtitles(LibraryStore store, FakePhone phone)
    {
        store.Setting("subtitleLanguages", "en");
        phone.Send(new { type = "watch", request = 40, id = "subtitled", quality = "480p", network = "away" });
        var preferred = await phone.Next("stream", 60000);
        var tracks = preferred?.GetProperty("subtitleTracks").EnumerateArray()
            .Select(t => (t.GetProperty("index").GetInt32(), t.GetProperty("language").GetString(), t.GetProperty("codec").GetString(), t.GetProperty("burn").GetBoolean())).ToArray() ?? [];
        Check(preferred?.GetProperty("kind").GetString() == "hls" && tracks.SequenceEqual([(0, "eng", "subrip", false), (1, "jpn", "ass", true)]),
            "a conversion lists the file's subtitles, and which of them the PC draws into the picture: " + string.Join(", ", tracks));
        Check(preferred?.GetProperty("subtitleTrack").GetInt32() == 0 && preferred?.GetProperty("subtitleTracks")[0].GetProperty("title").GetString() == "Full",
            "the conversion starts with the subtitles Settings › Playback prefers");

        // The file, asked for until the PC has read it out of the video.
        var resource = "subtitle/" + preferred?.GetProperty("streamId").GetString() + "/0";
        (byte[] Bytes, long Length, string? Error) read = default;
        for (var tries = 0; tries < 60; tries++)
        {
            read = await phone.Read(resource, 0, 65536);
            if (read.Error != "busy") break;
            await Task.Delay(500);
        }
        var text = read.Error is null && read.Bytes is { } bytes ? System.Text.Encoding.UTF8.GetString(bytes) : "";
        Check(text.Contains("00:00:02,000 --> 00:00:04,000") && text.Contains("Hello from the PC"), $"the phone reads text subtitles as SubRip, timed from the start of the video ({read.Error ?? text.Trim()})");
        Check((await phone.Read("subtitle/" + preferred?.GetProperty("streamId").GetString() + "/1", 0, 100)).Error == "gone", "subtitles the PC draws into the picture aren't sent as a file");

        phone.Send(new { type = "watch", request = 41, id = "subtitled", quality = "480p", network = "away", subtitle = 1 });
        var drawn = await phone.Next("stream", 60000);
        Check(drawn?.GetProperty("subtitleTrack").GetInt32() == 1, "the phone asks for styled subtitles with their own font, and the PC draws them into the picture");
        phone.Send(new { type = "watch", request = 43, id = "subtitled", quality = "480p", network = "away", subtitle = -1 });
        var none = await phone.Next("stream", 60000);
        Check(none?.GetProperty("subtitleTrack").ValueKind == System.Text.Json.JsonValueKind.Null, "the phone asks for no subtitles");
        // A watch the phone replaced while its subtitles were prepared leaves the newer one's stream alone, and is
        // answered that it was replaced, so the phone isn't left waiting for it.
        phone.Send(new { type = "watch", request = 50, id = "subtitled", quality = "480p", network = "away", subtitle = 1 });
        phone.Send(new { type = "watch", request = 51, id = "subtitled", quality = "480p", network = "away", subtitle = -1 });
        // The two answers in either order, and then 8 s more for a stream the replaced watch shouldn't send.
        System.Text.Json.JsonElement? newer = null, replaced = null, older = null;
        var until = DateTime.UtcNow.AddSeconds(60);
        while (DateTime.UtcNow < until && (newer is null || replaced is null))
        {
            if (await phone.Next("", 5000) is not { } answer) continue;
            var type = answer.GetProperty("type").GetString();
            var asked = answer.TryGetProperty("request", out var number) ? number.GetInt32() : 0;
            if (type == "stream" && asked == 51) newer = answer;
            else if (type == "stream" && asked == 50) older = answer;
            else if (type == "error" && asked == 50) replaced = answer;
        }
        for (var after = DateTime.UtcNow.AddSeconds(8); DateTime.UtcNow < after && older is null;)
            if (await phone.Next("stream", 1000) is { } late && late.GetProperty("request").GetInt32() == 50) older = late;
        var piece = await phone.Read("subtitle/" + newer?.GetProperty("streamId").GetString() + "/0", 0, 100);
        Check(newer?.GetProperty("request").GetInt32() == 51 && older is null && piece.Error is null or "busy",
            "a watch the phone replaced while its subtitles were prepared leaves the newer stream alone");
        Check(replaced?.GetProperty("request").GetInt32() == 50 && replaced?.GetProperty("code").GetString() == "replaced", "the replaced watch is answered that it was replaced");
        store.Setting("subtitleLanguages", "off");
        phone.Send(new { type = "watch", request = 44, id = "subtitled", quality = "480p", network = "away" });
        var off = await phone.Next("stream", 60000);
        Check(off?.GetProperty("subtitleTrack").ValueKind == System.Text.Json.JsonValueKind.Null, "with subtitles off in Settings › Playback, a conversion starts without them");
        // Another episode after subtitles were picked by hand on the phone: their language, ahead of Settings › Playback.
        phone.Send(new { type = "watch", request = 45, id = "subtitled", quality = "480p", network = "away", subtitleLanguage = "ja" });
        var hinted = await phone.Next("stream", 60000);
        Check(hinted?.GetProperty("subtitleTrack").ValueKind == System.Text.Json.JsonValueKind.Number && hinted?.GetProperty("subtitleTrack").GetInt32() == 1,
            "subtitles in the language picked for an earlier episode start the next one's conversion, though Settings › Playback says off");
        phone.Send(new { type = "watch", request = 46, id = "subtitled", quality = "480p", network = "away", subtitleLanguage = "de" });
        var unmatched = await phone.Next("stream", 60000);
        Check(unmatched?.GetProperty("subtitleTrack").ValueKind == System.Text.Json.JsonValueKind.Null, "a language the video has no subtitles in leaves them to Settings › Playback");
        store.Setting("subtitleLanguages", "");
    }

    static async Task<(int ExitCode, string Errors)> RunFfmpeg(string[] arguments)
    {
        var start = new ProcessStartInfo(Ffmpeg.Find()!) { UseShellExecute = false, CreateNoWindow = true, RedirectStandardError = true };
        foreach (var argument in arguments) start.ArgumentList.Add(argument);
        using var process = Process.Start(start)!;
        var errors = process.StandardError.ReadToEndAsync();
        using var limit = new CancellationTokenSource(TimeSpan.FromMinutes(2));
        await process.WaitForExitAsync(limit.Token);
        return (process.ExitCode, await errors);
    }

    // A converted stream carries sound: the track Settings › Playback prefers, then the one the phone picks. A conversion
    // for the phone once mapped no audio at all, and played silent.
    static async Task ConvertedSound(LibraryStore store, FakePhone phone, string data)
    {
        store.Setting("audioLanguages", "en");
        async Task<(System.Text.Json.JsonElement? Answer, double? Volume)> Watch(int request, int? audio, string id = "dual-audio", string? language = null)
        {
            phone.Send(audio is { } track
                ? new { type = "watch", request, id, quality = "480p", network = "away", audio = track }
                : language is not null ? new { type = "watch", request, id, quality = "480p", network = "away", audioLanguage = language }
                : (object)new { type = "watch", request, id, quality = "480p", network = "away" });
            var answer = await phone.Next("stream", 60000);
            if (answer is not { } a || a.GetProperty("kind").GetString() != "hls") return (answer, null);
            // The first piece, read as the phone reads it, and how loud its sound is.
            var resource = "stream/" + a.GetProperty("streamId").GetString() + "/0";
            var piece = new MemoryStream();
            for (var (offset, length, tries) = (0L, long.MaxValue, 0); offset < length && tries < 120;)
            {
                var read = await phone.Read(resource, offset, 262144);
                if (read.Error is not null) { Console.WriteLine($"read {resource} at {offset}: {read.Error}"); tries++; await Task.Delay(500); continue; }
                length = read.Length; piece.Write(read.Bytes); offset += read.Bytes.Length;
                if (read.Bytes.Length == 0) break;
            }
            var file = Path.Combine(data, $"piece-{request}.ts");
            await File.WriteAllBytesAsync(file, piece.ToArray());
            var (_, report) = await RunFfmpeg(["-hide_banner", "-nostdin", "-i", file, "-map", "0:a:0", "-af", "volumedetect", "-f", "null", "-"]);
            var mean = System.Text.RegularExpressions.Regex.Match(report, @"mean_volume: (-?[\d.]+|-inf) dB");
            return (answer, !mean.Success ? null : mean.Groups[1].Value == "-inf" ? double.NegativeInfinity : double.Parse(mean.Groups[1].Value, System.Globalization.CultureInfo.InvariantCulture));
        }

        var (preferred, loud) = await Watch(30, null);
        var tracks = preferred?.GetProperty("audioTracks").EnumerateArray().Select(t => (t.GetProperty("index").GetInt32(), t.GetProperty("language").GetString(), t.GetProperty("title").ToString())).ToArray() ?? [];
        Check(preferred?.GetProperty("kind").GetString() == "hls" && tracks.SequenceEqual([(0, "jpn", ""), (1, "eng", "English")]),
            "a 480p conversion lists the file's audio tracks for the phone: " + string.Join(", ", tracks));
        Check(preferred?.GetProperty("audioTrack").GetInt32() == 1 && loud > -40,
            $"a 480p conversion has sound, in the language Settings › Playback prefers over the file's default (mean {loud} dB)");
        var (picked, quiet) = await Watch(31, 0);
        Check(picked?.GetProperty("audioTrack").GetInt32() == 0 && quiet < -80, $"the phone picks another audio track of a conversion (mean {quiet} dB)");
        // The next episode of what the phone plays, with the audio picked by hand for the last one: ahead of Settings › Playback.
        var (hinted, _) = await Watch(40, null, language: "ja");
        Check(hinted?.GetProperty("audioTrack").GetInt32() == 0, "the next episode's conversion starts in the language picked on the phone for the last one, though Settings › Playback prefers English");
        var (unknownHint, _) = await Watch(41, null, language: "de");
        Check(unknownHint?.GetProperty("audioTrack").GetInt32() == 1, "a language the file doesn't have leaves the pick to Settings › Playback");
        var (outOfRange, _) = await Watch(32, 7);
        Check(outOfRange?.GetProperty("audioTrack").GetInt32() == 1, "a track the file doesn't have falls back to the preferred one");
        // A track the file names no language for is English to ffmpeg; the PC's player knows better, and so does this.
        string? Language(System.Text.Json.JsonElement? answer, int index) => answer?.GetProperty("audioTracks")[index].GetProperty("language").GetString();
        var (untagged, untaggedLoud) = await Watch(34, null, "untagged-audio");
        Check(untagged?.GetProperty("audioTrack").GetInt32() == 1 && Language(untagged, 0) is null && Language(untagged, 1) == "eng" && untaggedLoud > -40,
            $"a track without a language isn't taken for English (mean {untaggedLoud} dB)");
        var fileKey = LibraryStore.TrackLanguageFile(Path.Combine(data, "Untagged Audio (2025).mkv"))!;
        store.Setting(LibraryStore.TrackLanguageKey(fileKey, true, 1), "ja");
        store.Setting("audioLanguages", "ja, en");
        var (identified, _) = await Watch(35, null, "untagged-audio");
        Check(identified?.GetProperty("audioTrack").GetInt32() == 0 && Language(identified, 0) == "ja",
            "a track without a language has the one identified while it played on the PC, and Settings › Playback picks by it");
        store.Setting("audioLanguages", "");
        var (unranked, _) = await Watch(33, null);
        Check(unranked?.GetProperty("audioTrack").GetInt32() == 0, "with no preference that matches, a conversion starts with the file's default track");
    }
}
