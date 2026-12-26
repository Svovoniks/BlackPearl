using System.Diagnostics;
using System.Text.Json;
using BlackPearl.Core;

// The phone host (src/BlackPearl.Desktop/PhoneHost.cs) end to end: the desktop app's own executable, started as BlackPearl
// starts it when it closes, serves a paired phone through a local room server. The phone browses the library, reads the
// video, saves how far it got, and is told the remote has nothing to control. The host ends once BlackPearl opens the
// library, and doesn't start while it is open. Uses the Release build of the desktop app, which the test scripts build first.
static class PhoneHostFixture
{
    public static async Task Run(string url, string directory, Action<bool, string> check)
    {
        var exe = Path.GetFullPath(Path.Combine("src", "BlackPearl.Desktop", "bin", "Release", "net10.0-windows10.0.17763.0", "BlackPearl.exe"));
        check(File.Exists(exe), "the desktop app's Release build is there for the phone host checks");
        if (!File.Exists(exe)) return;

        var data = Path.Combine(directory, "phone-host-library");
        var videos = Path.Combine(data, "videos");
        Directory.CreateDirectory(videos);
        var path = Path.Combine(videos, "Night Signal (2024).mkv");
        var bytes = Enumerable.Range(0, 300000).Select(i => (byte)(i * 7 % 253)).ToArray();
        File.WriteAllBytes(path, bytes);
        var hostKey = PersistentRooms.NewKey();
        var pcId = PhoneRemoteProtocol.PcId(hostKey);
        var phone = new PairedPhone(PhoneRemoteProtocol.NewHex(16), "Smoke phone", PhoneRemoteProtocol.NewHex(32), Wire.Now, Wire.Now);
        var id = "night-signal";
        {
            var store = new LibraryStore(data);
            store.Save(new MediaItem(id, path, "Night Signal", "Movie", 2024, RuntimeMinutes: 105));
            store.SetSettings([
                new("server", url), new("phoneRemote", "on"), new("phoneRemoteHostKey", hostKey), new("phoneRemotePhones", Wire.Serialize(new[] { phone })),
                new("folders", Wire.Serialize(new[] { new LibraryFolder(videos, "Movies") })),
                // Not the first run's notice beside the icon: the checks shouldn't pop one up on the desktop.
                new("phoneHostIntroduced", "1"), new("phoneRemoteCanStart", "off"),
            ]);
            // A film added before its file, which Acquire gets with a stand-in plugin that saves the file where it's sent.
            WantedTitles.Add(store, data, new WantedTitle(WantedTitles.Key("tmdb", "movie", 4242), "tmdb", 4242, "movie", "Movie", "Quiet Harbor", 2024, [], false, Wire.Now), [], 0, false);
        }
        var plugin = Path.Combine(data, "plugins", "smoke-saver");
        Directory.CreateDirectory(plugin);
        File.WriteAllText(Path.Combine(plugin, "plugin.json"), """{ "id": "smoke-saver", "name": "Smoke saver", "contentTypes": ["movie"], "command": "acquire.ps1", "timeoutSeconds": 60 }""");
        File.WriteAllText(Path.Combine(plugin, "acquire.ps1"), """
            $request = [Console]::In.ReadToEnd() | ConvertFrom-Json
            New-Item -ItemType Directory -Force -Path $request.targetDirectory | Out-Null
            [IO.File]::WriteAllBytes((Join-Path $request.targetDirectory 'Quiet Harbor (2024).mkv'), [byte[]](1..250))
            @{ success = $true; message = 'Saved' } | ConvertTo-Json -Compress
            """);
        // The app's instance mutex for this library, which BlackPearl holds while it has the library open.
        var appMutex = @"Local\Watchroom-" + LibraryIdentity.Hash(Path.GetFullPath(data).ToUpperInvariant());

        Process Start()
        {
            var start = new ProcessStartInfo(exe) { UseShellExecute = false, WorkingDirectory = Path.GetDirectoryName(exe)! };
            foreach (var argument in new[] { "--phone-host", "--data-dir", data }) start.ArgumentList.Add(argument);
            // A dev launch's switch must not leak into the check.
            start.Environment.Remove("BLACKPEARL_PHONE_HOST"); start.Environment.Remove("BLACKPEARL_DATA"); start.Environment.Remove("BLACKPEARL_PLUGINS");
            // The home-network listener on this PC only: listening on the network would raise Windows Firewall's prompt.
            start.Environment["BLACKPEARL_PHONE_LAN"] = "loopback";
            return Process.Start(start)!;
        }

        using (var open = new Mutex(true, appMutex))
        {
            using var refused = Start();
            check(refused.WaitForExit(15000), "the phone host doesn't start while BlackPearl has the library open");
            open.ReleaseMutex();
        }

        using var host = Start();
        try
        {
            await using var link = await Connect(url, pcId, phone, check);
            if (link is null) return;
            link.Send(new { type = "hello", protocol = 1, app = "smoke", device = "Smoke phone" });
            var welcome = await link.Next("welcome", 10000);
            // Where phones reach the host on the home network (on this PC only here: BLACKPEARL_PHONE_LAN=loopback).
            var lanPort = welcome is { } lw && lw.TryGetProperty("lan", out var lanField) ? lanField.GetProperty("port").GetInt32() : 0;
            check(lanPort is >= PhoneRemoteProtocol.LanPort and < PhoneRemoteProtocol.LanPort + PhoneRemoteProtocol.LanPorts &&
                welcome!.Value.GetProperty("lan").GetProperty("addresses").EnumerateArray().Select(a => a.GetString()).SequenceEqual(["127.0.0.1"]),
                "the phone host tells the phone where it listens on the home network");
            check(welcome is { } w && w.GetProperty("features").EnumerateArray().Select(x => x.GetString()).SequenceEqual(["library", "watch", "queues", "unwatched", "mark-watched", "hide-continue", "missing", "versions", "tv-targets-v1", "acquire", "add-title", "ping", "media-links"]) && !w.GetProperty("canStart").GetBoolean(),
                "the phone host welcomes the phone with the library, watching, queues, the unwatched list, watched marks, removing from Continue watching, missing episodes, choosing versions, Acquire and Add titles, and the PC's settings");
            check(await link.Next("state", 5000) is { } state && !state.GetProperty("media").GetBoolean(), "the phone host says nothing is playing");
            link.Send(new { type = "command", action = "toggle" });
            check(await link.Next("error", 5000) is { } nothing && nothing.GetProperty("code").GetString() == "nothing-playing" &&
                nothing.GetProperty("message").GetString()!.Contains("isn't open", StringComparison.Ordinal), "the remote's buttons say BlackPearl isn't open on the PC");

            link.Send(new { type = "browse", request = 1, category = 0, page = 0 });
            var page = await link.Next("page", 15000);
            check(page is { } p && p.GetProperty("entries").EnumerateArray().Any(e => e.GetProperty("id").GetString() == id && e.GetProperty("playable").GetBoolean()),
                "a phone browses the library while BlackPearl is closed");

            link.Send(new { type = "watch", request = 2, id, quality = "original", network = "home" });
            var stream = await link.Next("stream", 20000);
            check(stream is { } s && s.GetProperty("kind").GetString() == "file" && s.GetProperty("length").GetInt64() == bytes.Length, "a phone starts watching a video while BlackPearl is closed");
            if (stream is { } watching && await link.MediaOpened())
            {
                var read = await link.Read(watching.GetProperty("resource").GetString()!, 1000, 50000);
                check(read.Error is null && read.Length == bytes.Length && read.Bytes.SequenceEqual(bytes[1000..51000]), "the phone reads the video's bytes from the phone host");
            }

            link.Send(new { type = "progress", id, positionMs = 754000, durationMs = 6300000, final = true });
            var store = new LibraryStore(data);
            var saved = false;
            for (var waited = 0; waited < 5000 && !saved; waited += 100) { saved = store.Setting("position:" + id) == "754000" && store.Setting("played:" + id) is not null; if (!saved) await Task.Delay(100); }
            check(saved, "progress made on the phone while BlackPearl is closed is saved to the library");
            // Next in the credits: the phone leaves the video in its last tenth.
            link.Send(new { type = "progress", id, positionMs = 5900000, durationMs = 6300000, final = true });
            var finished = false;
            for (var waited = 0; waited < 5000 && !finished; waited += 100) { finished = store.Setting("watched:" + id) == "true" && store.Setting("position:" + id) == "0"; if (!finished) await Task.Delay(100); }
            check(finished, "a video the phone leaves in its credits is marked watched");
            // The phone goes on reporting over the stream of the video it has just finished: back from the background in the
            // credits, playing on after the end, and as its player closes. None of it is a rewatch.
            async Task<bool> Reported(long positionMs, bool ended, bool final)
            {
                var before = store.Setting("played:" + id);
                await Task.Delay(20);
                link.Send(new { type = "progress", id, positionMs, durationMs = 6300000, ended, final });
                for (var waited = 0; waited < 5000; waited += 100) { if (store.Setting("played:" + id) != before) return true; await Task.Delay(100); }
                return false;
            }
            var firstWatch = true;
            foreach (var (at, ended, final) in new[] { (6000000L, false, false), (6300000L, true, false), (6300000L, true, true) })
                firstWatch &= await Reported(at, ended, final) && store.Setting("rewatch:" + id) is null && store.Setting("watched:" + id) == "true";
            check(firstWatch, "what a phone reports over the stream of a video it has just watched for the first time starts no rewatch");
            // The phone asks for the same video again to get past a stall: the same viewing goes on, still no rewatch.
            link.Send(new { type = "watch", request = 19, id, quality = "original", network = "home" });
            check(await link.Next("stream", 20000) is not null && await Reported(6100000, false, false) && store.Setting("rewatch:" + id) is null,
                "asking again for the video a phone has just watched for the first time goes on with that viewing, not a rewatch");
            // Its player closes; watching it again later starts a stream of a watched video: the phone's place is the
            // rewatch's, and it stays watched.
            link.Send(new { type = "stream-stop" });
            link.Send(new { type = "watch", request = 20, id, quality = "original", network = "home" });
            check(await link.Next("stream", 20000) is not null, "a phone starts watching a watched video again");
            link.Send(new { type = "progress", id, positionMs = 120000, durationMs = 6300000 });
            var rewatching = false;
            for (var waited = 0; waited < 5000 && !rewatching; waited += 100) { rewatching = store.Setting("rewatch:" + id) == "120000"; if (!rewatching) await Task.Delay(100); }
            check(rewatching && store.Setting("watched:" + id) == "true" && store.Setting("position:" + id) == "0",
                "a phone watching a watched video again saves its place as the rewatch's, and the video stays watched");
            link.Send(new { type = "progress", id, positionMs = 5900000, durationMs = 6300000, final = true });
            var rewatched = false;
            for (var waited = 0; waited < 5000 && !rewatched; waited += 100) { rewatched = store.Setting("rewatch:" + id) == "0"; if (!rewatched) await Task.Delay(100); }
            check(rewatched && store.Setting("watched:" + id) == "true", "a rewatch the phone leaves in its credits is seen to the end");
            check(await Reported(3000000, false, false) && store.Setting("rewatch:" + id) == "0",
                "a phone that plays on after its rewatch reached the end doesn't start it again");

            // The phone's own watched mark, which saves before the phone hears it's done.
            link.Send(new { type = "mark-watched", request = 4, id, level = "movie", watched = false });
            check(await link.Next("done", 5000) is { } unmarked && unmarked.GetProperty("request").GetInt64() == 4 && store.Setting("watched:" + id) == "false",
                "a phone marks a video unwatched while BlackPearl is closed");
            link.Send(new { type = "browse", request = 5, unwatched = true, page = 0 });
            check(await link.Next("page", 15000) is { } unwatched && unwatched.GetProperty("location").GetString() == "Unwatched" &&
                unwatched.GetProperty("entries").EnumerateArray().Select(e => (e.GetProperty("id").GetString(), e.GetProperty("homeSection").GetString())).SequenceEqual([(id, "unwatched")]),
                "a phone lists the titles not started, with the one it marked unwatched");
            link.Send(new { type = "mark-watched", request = 6, id, level = "movie", watched = true });
            check(await link.Next("done", 5000) is { } marked && marked.GetProperty("request").GetInt64() == 6 && store.Setting("watched:" + id) == "true",
                "a phone marks a video watched while BlackPearl is closed");
            link.Send(new { type = "mark-watched", request = 7, id, level = "album", watched = true });
            check(await link.Next("error", 5000) is { } invalid && invalid.GetProperty("code").GetString() == "invalid" && invalid.GetProperty("request").GetInt64() == 7,
                "a watched mark for something the PC doesn't mark is refused");
            // Removing from Continue watching saves when, and its Undo forgets it.
            link.Send(new { type = "hide-continue", request = 8, id });
            check(await link.Next("done", 5000) is { } hid && hid.GetProperty("request").GetInt64() == 8 && long.TryParse(store.Setting(LibraryHome.HiddenPrefix + id), out _),
                "a phone removes a title from Continue watching while BlackPearl is closed");
            link.Send(new { type = "hide-continue", request = 9, id, hidden = false });
            check(await link.Next("done", 5000) is { } shown && shown.GetProperty("request").GetInt64() == 9 && store.Setting(LibraryHome.HiddenPrefix + id) is null,
                "a phone puts a title it removed back in Continue watching");
            link.Send(new { type = "hide-continue", request = 10, id = "not-in-library" });
            check(await link.Next("error", 5000) is { } gone && gone.GetProperty("code").GetString() == "gone" && gone.GetProperty("request").GetInt64() == 10,
                "removing a title the library doesn't have is refused");

            link.Send(new { type = "play", request = 3, id, positionMs = 1000 });
            check(await link.Next("error", 5000) is { } refusedPlay && refusedPlay.GetProperty("code").GetString() == "not-allowed",
                "Continue on PC from the phone host follows the PC's setting for phones starting videos");

            // Acquire while BlackPearl is closed: the host runs the PC's plugin, then scans, and the film plays on the phone.
            var filmKey = WantedTitles.Key("tmdb", "movie", 4242);
            async Task<JsonElement?> Film(long request)
            {
                link.Send(new { type = "browse", request, category = 0, page = 0, missing = true });
                return await link.Next("page", 15000) is { } listed ? listed.GetProperty("entries").EnumerateArray().FirstOrDefault(e => e.GetProperty("title").GetString() == "Quiet Harbor") : null;
            }
            check(await Film(30) is { ValueKind: JsonValueKind.Object } missing && !missing.GetProperty("playable").GetBoolean(), "a phone sees the film the PC is missing while BlackPearl is closed");
            link.Send(new { type = "acquire-options", request = 31, id = filmKey, level = "movie" });
            check(await link.Next("acquire-options", 10000) is { } offered && offered.GetProperty("plugin").GetString() == "smoke-saver" &&
                offered.GetProperty("plugins").EnumerateArray().Select(p => p.GetProperty("id").GetString()).SequenceEqual(["smoke-saver"]),
                "the phone host offers the PC's acquisition plugins for a missing film");
            link.Send(new { type = "acquire-start", request = 32, id = filmKey, level = "movie", plugin = "smoke-saver", remember = false });
            check(await link.Next("acquire-done", 60000) is { } acquired && acquired.GetProperty("success").GetBoolean() && acquired.GetProperty("request").GetInt64() == 32,
                "the phone host runs the plugin a phone chose and says it succeeded");
            var arrived = false;
            for (var attempt = 0; attempt < 30 && !arrived; attempt++)
            {
                arrived = await Film(33 + attempt) is { ValueKind: JsonValueKind.Object } film && film.GetProperty("playable").GetBoolean();
                if (!arrived) await Task.Delay(500);
            }
            check(arrived, "the film a phone acquired while BlackPearl is closed is found by the phone host's scan and plays on the phone");

            // BlackPearl opens the library, then connects for phones itself. The host keeps the phone's link until the room
            // server has handed the PC's id to the app, so the phone isn't left with neither, and then ends.
            // Held to the end and closed, not released: the awaits below can resume on another thread.
            using var app = new Mutex(true, appMutex);
            check(!host.WaitForExit(1500) && !await link.Closed(10), "the phone host keeps the phone's link while BlackPearl is still connecting");
            // The app also takes the home-network port over: it waits for the host to let go of it rather than moving to another,
            // so phones find the app where they knew the host.
            using var appLink = new PhoneRemoteHost(new PhoneRemoteOptions { Server = url, HostKey = hostKey, PcName = "Test PC", AppVersion = "0.0.0-test", Store = new SettingsStore(store),
                Lan = new PhoneLanOptions { LoopbackOnly = true, Port = lanPort, SiblingRunning = () => !host.HasExited } });
            appLink.Start();
            check(host.WaitForExit(5000), "the phone host ends once BlackPearl has taken the phones over");
            check(await link.Closed(10000), "the phone's link to the phone host closes when it ends, for BlackPearl to take the phone over");
            check(await Until(() => appLink.Lan is { State: "listening" }, 5000) && appLink.Lan!.Port == lanPort, "BlackPearl listens on the home-network port the phone host had, once it has ended");
            await using (var direct = await FakePhone.Connect($"http://127.0.0.1:{lanPort}", pcId, phone.Id, phone.Secret))
                check(await direct.Opened(), "a phone reaches BlackPearl on the home network at the address it knew");
        }
        finally { if (!host.HasExited) { host.Kill(); host.WaitForExit(5000); } }
    }

    static async Task<bool> Until(Func<bool> condition, int milliseconds)
    {
        for (var waited = 0; waited < milliseconds; waited += 50) { if (condition()) return true; await Task.Delay(50); }
        return condition();
    }

    // The host needs a moment to start and reach the room server; until then the phone's offer goes unanswered.
    static async Task<FakePhone?> Connect(string url, string pcId, PairedPhone phone, Action<bool, string> check)
    {
        for (var attempt = 0; attempt < 6; attempt++)
        {
            var link = await FakePhone.Connect(url, pcId, phone.Id, phone.Secret);
            if (await link.Opened(5000)) { check(true, "a paired phone connects to the phone host"); return link; }
            await link.DisposeAsync();
        }
        check(false, "a paired phone connects to the phone host");
        return null;
    }

    sealed class SettingsStore(LibraryStore library) : IPairedPhoneStore
    {
        public IReadOnlyList<PairedPhone> Load() => Wire.Read<List<PairedPhone>>(library.Setting("phoneRemotePhones") ?? "[]");
        public void Save(IReadOnlyList<PairedPhone> phones) => library.Setting("phoneRemotePhones", Wire.Serialize(phones));
    }
}