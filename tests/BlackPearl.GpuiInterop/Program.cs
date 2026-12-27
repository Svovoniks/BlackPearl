using BlackPearl.Core;

// The Rust test passes its temporary invitation or pairing link on stdin.
// Keep these out of the command line and all test output.
var endpoint = Environment.GetEnvironmentVariable("BLACKPEARL_TEST_SERVER")!;
if (!Uri.TryCreate(endpoint, UriKind.Absolute, out var address) || !address.IsLoopback ||
    address.Host != "127.0.0.1" || address.Scheme != "http")
    throw new InvalidOperationException("The interoperability fixture requires a local server.");
var input = Console.ReadLine() ?? throw new IOException("Missing test request");
using var deadline = new CancellationTokenSource(TimeSpan.FromSeconds(55));
var cancel = deadline.Token;
switch (args.Single())
{
    case "room": await Room(input); break;
    case "phone": await Phone(input); break;
    case "seed": Seed(); break;
    case "verify": Verify(); break;
    default: throw new ArgumentException("Unknown test");
}

static void Require(bool condition, string reason)
{
    if (!condition) throw new InvalidDataException(reason);
}

static void Seed()
{
    var dir = Path.GetFullPath("original");
    var library = new LibraryStore(dir);
    var posters = Directory.CreateDirectory(Path.Combine(dir, "posters"));
    var poster = Path.Combine(posters.FullName, "cover.png");
    File.WriteAllBytes(poster, Convert.FromBase64String(
        "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="));
    var media = Directory.CreateDirectory("videos").FullName;
    string FileFor(string name)
    {
        var path = Path.Combine(media, name);
        File.WriteAllBytes(path, [1, 2, 3]);
        return path;
    }
    library.Setting("folders", Wire.Serialize(new[] { new LibraryFolder(media) }));
    library.Save(new("film", FileFor("Harbour.mkv"), "Гавань", "Movie", 2025, Poster: poster,
        ProviderTitle: "Harbour", LockedFields: ["Title"], Genres: ["Drama"], FileRuntimeMinutes: 95,
        FileVideoWidth: 1920, FileVideoHeight: 1080));
    for (int i = 1; i <= 2; i++)
        library.Save(new($"ep{i}", FileFor($"Tide.S01E0{i}.mkv"), $"Part {i}", "Show",
            Series: "Tide", Season: 1, Episode: i, EpisodeTitle: $"Part {i}", SeriesPoster: poster,
            SeasonTitle: "First", ProviderIds: new() { ["tvmaze"] = "123" }));
    library.Save(new("song", FileFor("Soundtrack.flac"), "Opening", "Music", Series: "Album",
        Artist: "Quartet", Season: 1, Episode: 1, DurationSeconds: 193));
    library.Setting("queues", Wire.Serialize(new[] { new SavedQueue("q", "Tonight", ["ep2", "film", "ep2"]) }));
    library.Setting("position:film", "90876");
    library.Setting("watched:ep1", "true");
    library.Setting("rewatch:ep1", "54321");
    library.Setting("phoneRemote", "on");
}

static void Verify()
{
    var dir = Path.GetFullPath("imported");
    var library = new LibraryStore(dir);
    var items = library.All().ToDictionary(x => x.Id);
    Require(items.Count == 4 && items["song"] is { IsMusic: true, DurationSeconds: 193, Artist: "Quartet" },
        "Track or duration lost");
    var poster = Path.Combine(dir, "posters", "cover.png");
    Require(items["film"] is { ShownTitle: "Гавань", Overview: "New overview", FileVideoWidth: 1920,
        RuntimeMinutes: 95, Genres: ["Drama"] } film && film.Poster == poster && File.Exists(poster),
        "Film edit, local poster, locked title or media details lost");
    Require(items["ep1"].ShowId is not null && items["ep1"].ShowId == items["ep2"].ShowId &&
        items["ep1"].SeasonId == items["ep2"].SeasonId && items["ep1"].SeriesPoster == poster &&
        items["ep2"].EpisodeTitle == "Finale", "Series or episode lost");
    Require(library.Setting("rewatch:ep1") == "54321" && library.Setting("position:film") == "102030" &&
        library.Setting("watched:ep2") == "true", "Progress lost");
    Require(Wire.Read<SavedQueue[]>(library.Setting("queues")!) is
        [{ Name: "Tonight", MediaIds: ["ep2", "film", "ep2", "ep1"] }], "Queue order lost");
    Require(library.Setting("phoneRemote") == null, "Original device setting copied");
    Console.WriteLine("Desktop reread all four edited items, artwork, progress and queue");
}

async Task Wait(Func<bool> predicate)
{
    while (!predicate()) await Task.Delay(25, cancel);
}

async Task Room(string invitation)
{
    await using var peer = new RoomClient();
    await peer.ConnectAsync(endpoint, "Desktop", invitation);
    await peer.DirectControlsReady.WaitAsync(cancel);
    await Wait(() => peer.Snapshot?.Media?.Title == "From Rust");
    Require(peer.Identity is { Host: false, Owner: false }, "Guest role");
    var media = peer.Snapshot!.Media!;
    var source = await peer.GetSourceAsync(media, cancel);
    var first = await source.ReadAsync(1234, 32768, cancel);
    Require(first.Length == 32768 && first.Select((b, i) => b == (i + 1234) % 251).All(v => v),
        "The desktop read different media bytes");
    Console.WriteLine("Desktop received the Rust stream");
    await Wait(() => peer.Snapshot is { LibraryBrowsing: true, GuestPointers: true, Queue: ["Harbour", "Tide"],
        Tracks.Subtitles.AssetId: not null });
    var snapshot = peer.Snapshot!;
    var subtitle = snapshot.Media!.Subtitles!.Single(s => s.Id == snapshot.Tracks!.Subtitles!.AssetId);
    var captions = await peer.GetSourceAsync(subtitle, cancel);
    var text = await captions.ReadAsync(0, checked((int)subtitle.Length), cancel);
    Require(System.Text.Encoding.UTF8.GetString(text) == "1\n00:00:00,000 --> 00:00:01,000\nПорт\n",
        "Subtitle transfer differed");
    var page = new TaskCompletionSource<LibraryBrowsePage>(TaskCreationOptions.RunContinuationsAsynchronously);
    peer.Message += msg =>
    {
        if (msg.Type == "catalog-page" && msg.Number == 42)
            page.TrySetResult(Wire.Read<LibraryBrowsePage>(msg.Data!));
    };
    peer.Send(new("catalog-browse", Number: 42, Data: Wire.Serialize(new LibraryBrowseRequest())));
    Require(await page.Task.WaitAsync(cancel) is { Total: 1, Entries: [{ Id: "harbour", Title: "Harbour" }] },
        "Unexpected shared library page");
    await Wait(() => peer.Snapshot?.LibraryActivity?.Peer == peer.Identity!.Peer);
    Require(peer.Snapshot!.LibraryActivity!.View is null, "Private browsing view sent to the room");
    peer.Send(new("catalog-release"));
    await Wait(() => peer.Snapshot?.LibraryActivity == null);
    Console.WriteLine("Desktop read the shared library, queue and subtitle");
    peer.Send(new("playback", Data: Wire.Serialize(new PlaybackState(0, media.Id, false, 4200, 0, Seek: true))));
    await Wait(() => peer.Snapshot?.Playback is { Playing: false, PositionMs: 4200 });
    var path = Path.GetFullPath("desktop.mkv");
    await File.WriteAllBytesAsync(path, Enumerable.Range(0, 300000).Select(i => (byte)(i % 239)).ToArray(), cancel);
    await peer.StartStreamAsync(RoomClient.PrepareHostedFile(path, "From desktop"), false, ct: cancel);
    Require(peer.Identity!.Host, "The desktop did not take the streaming role");
    peer.Send(new("controls", Number: 1));
    await Wait(() => peer.Snapshot?.Playback is { Playing: false, PositionMs: 5600 });
    Console.WriteLine("Desktop received the viewer seek after the handover");
}

async Task Phone(string link)
{
    var query = System.Web.HttpUtility.ParseQueryString(new Uri(link).Query);
    Require(query["server"] == endpoint, "Pairing server");
    var pc = query["pc"]!;
    string id, key;
    await using (var pairing = await FakePhone.Connect(endpoint, pc, "pair", query["code"]!))
    {
        Require(await pairing.Opened(), "Pairing channel did not open");
        pairing.Send(new { type = "hello", protocol = 1, app = "test", device = "Test phone" });
        Require(await pairing.Next("welcome") != null, "No pairing welcome");
        pairing.Send(new { type = "pair", name = "Test phone" });
        var paired = await pairing.Next("paired") ?? throw new IOException("No paired response");
        id = paired.GetProperty("phoneId").GetString()!;
        key = paired.GetProperty("secret").GetString()!;
        Require(await pairing.Next("state") != null, "No initial playback state");
    }
    Console.WriteLine("Phone paired with the Rust host");
    await using var phone = await FakePhone.Connect(endpoint, pc, id, key);
    Require(await phone.Opened(), "Paired phone could not reconnect");
    phone.Send(new { type = "hello", protocol = 1, app = "test", device = "Test phone", features = new[] { "ping" } });
    Require(await phone.Next("welcome") != null, "No return welcome");
    Require(await phone.Next("state") is { } state && state.GetProperty("volume").GetInt32() == 40,
        "Returned phone did not receive the current state");
    phone.Send(new { type = "browse", request = 7 });
    var page = await phone.Next("page") ?? throw new IOException("No library page");
    Require(page.GetProperty("request").GetInt64() == 7 && page.GetProperty("total").GetInt32() == 1,
        "Phone did not receive the synthetic collection");
    var movie = page.GetProperty("entries")[0].GetProperty("id").GetString();
    phone.Send(new { type = "watch", request = 8, id = movie, network = "home", quality = "original" });
    var stream = await phone.Next("stream") ?? throw new IOException("No stream description");
    Require(await phone.MediaOpened(), "No media channel");
    var response = await phone.Read(stream.GetProperty("resource").GetString()!, 131, 32768);
    Require(response.Error == null && response.Length == 300000 && response.Bytes.Length == 32768 &&
        response.Bytes.Select((b, i) => b == (i + 131) % 251).All(v => v), "Phone media bytes");
    phone.Send(new { type = "command", action = "seek-by", value = -10000 });
    phone.Send(new { type = "command", action = "toggle" });
    Require(await phone.Next("state") is { } playing && playing.GetProperty("playing").GetBoolean(),
        "Playback change did not reach the phone");
    Console.WriteLine("Phone reconnected, browsed, read and controlled playback");
}
