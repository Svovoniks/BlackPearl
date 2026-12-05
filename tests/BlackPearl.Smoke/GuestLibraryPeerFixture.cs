using System.Collections.Concurrent;
using BlackPearl.Core;

static class GuestLibraryPeerFixture
{
    public static async Task RunIsolated(string sdk, string serverDll, string root, string video, Action<bool, string> check)
    {
        var listener = new System.Net.Sockets.TcpListener(System.Net.IPAddress.Loopback, 0); listener.Start();
        var port = ((System.Net.IPEndPoint)listener.LocalEndpoint).Port; listener.Stop();
        var url = $"http://localhost:{port}";
        var start = new System.Diagnostics.ProcessStartInfo(sdk) { UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
        start.ArgumentList.Add(serverDll); start.ArgumentList.Add("--urls"); start.ArgumentList.Add(url);
        start.Environment["BLACKPEARL_DATA"] = System.IO.Path.Combine(root, "guest-library-server");
        using var process = System.Diagnostics.Process.Start(start)!;
        var output = process.StandardOutput.ReadToEndAsync(); var errors = process.StandardError.ReadToEndAsync();
        try
        {
            using var http = new HttpClient(); var ready = false;
            for (var i = 0; i < 80; i++)
            {
                try { if ((await http.GetAsync(url + "/health")).IsSuccessStatusCode) { ready = true; break; } } catch (HttpRequestException) { }
                await Task.Delay(100);
            }
            if (!ready) throw new Exception("Guest library test server did not start");
            await Run(url, video, check);
            await RunMemberLibrary(url, video, check);
        }
        finally { if (!process.HasExited) process.Kill(true); await process.WaitForExitAsync(); await Task.WhenAll(output, errors); }
    }
    public static async Task Run(string server, string video, Action<bool, string> check)
    {
        var homeStore = new LibraryStore(Path.Combine(Path.GetDirectoryName(Path.GetFullPath(video))!, "guest-home-" + Guid.NewGuid().ToString("N")));
        homeStore.Setting("position:direct-video", "15000");
        await using var host = new RoomClient(homeStore); await using var guest = new RoomClient();
        var hostReady = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var guestReady = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        host.LibraryPeerReady += _ => hostReady.TrySetResult(); guest.LibraryPeerReady += _ => guestReady.TrySetResult();
        await host.ConnectAsync(server, "Library Host", persistent: true); await guest.ConnectAsync(server, "Library Guest", host.Identity!.Room);
        host.Send(new("admit", Target: guest.Identity!.Peer));
        await Task.WhenAll(hostReady.Task, guestReady.Task, guest.DirectControlsReady).WaitAsync(TimeSpan.FromSeconds(25));
        host.SetHostedLibrary([new MediaItem("direct-video", video, "Direct browsing fixture", "Movie")]);
        var artworkBytes = Convert.ToBase64String(Enumerable.Range(0, 60000).Select(index => (byte)(index % 251)).ToArray());
        host.LibraryArtwork = _ => artworkBytes;
        LibraryBrowsePage? directPage = null; bool directStarted = false;
        LibraryBrowsePage? homePage = null; bool homeDenied = false;
        var artworkParts = new ConcurrentDictionary<int, string>();
        guest.Message += message =>
        {
            if (message.Type == "catalog-page" && message.Number == 1001) directPage = Wire.Read<LibraryBrowsePage>(message.Data!);
            if (message.Type == "catalog-page" && message.Number == 1002) homePage = Wire.Read<LibraryBrowsePage>(message.Data!);
            if (message.Type == "catalog-error" && message.Number == 1006) homeDenied = true;
            if (message.Type == "catalog-started") directStarted = true;
            if (message.Type == "catalog-artwork-chunk" && message.Number == 1003)
            { var part = Wire.Read<LibraryArtworkChunk>(message.Data!); artworkParts[part.Index] = part.Data; }
        };
        async Task AwaitDirect(Func<bool> condition, string name)
        {
            var until = DateTime.UtcNow.AddSeconds(25);
            while (!condition() && DateTime.UtcNow < until) await Task.Delay(20);
            check(condition(), name);
        }
        host.Send(new("catalog-permission", Number: 1));
        await AwaitDirect(() => guest.Snapshot?.LibraryBrowsing == true, "guest receives library permission over the peer connection");
        guest.Send(new("catalog-browse", Number: 1001, Data: Wire.Serialize(new LibraryBrowseRequest())));
        await AwaitDirect(() => directPage?.Entries.Length == 1 && host.Snapshot?.LibraryActivity?.Peer == guest.Identity.Peer,
            "integrated guest browsing acquires the host-authoritative lock");
        guest.Send(new("catalog-browse", Number: 1002, Data: Wire.Serialize(new LibraryBrowseRequest(Home: true, Seed: 5))));
        await AwaitDirect(() => homePage?.Entries.Any(entry => entry.HomeSection == "continue" && entry.PositionMs == 15000) == true &&
            homePage.Entries.Any(entry => entry.HomeSection == "mystery"), "guest Home receives host resume progress and a mystery pick over the peer connection");
        LibraryDraw? drawn = null;
        guest.Message += message => { if (message.Type == "catalog-drawn" && message.Number == 1007) drawn = Wire.Read<LibraryDraw>(message.Data!); };
        check(guest.StreamerDrawsTitles && !host.StreamerDrawsTitles, "the streamer tells the browsing guest it draws Home's random pick");
        host.SetHostedLibrary([new MediaItem("direct-video", video, "Direct browsing fixture", "Movie"), new MediaItem("unstarted-video", video + ".copy", "Unstarted fixture", "Movie", 2001)]);
        guest.Send(new("catalog-draw", Number: 1007, Data: Wire.Serialize(new LibraryDrawRequest("Movie"))));
        await AwaitDirect(() => drawn is { Entry: { Id: "unstarted-video", Year: 2001, HomeSection: "draw" }, Matches: 1, Unseen: 1 },
            "the guest's random pick is drawn from the streamer's unstarted titles over the peer connection");
        host.SetHostedLibrary([new MediaItem("direct-video", video, "Direct browsing fixture", "Movie")]);
        var directView = new LibraryBrowseView(new(), 1, .25, "direct-video", "direct-video");
        guest.Send(new("catalog-follow", Data: Wire.Serialize(directView)));
        await AwaitDirect(() => host.Snapshot?.LibraryActivity?.View == directView, "guest scroll, hover, and selected video reach the host mirror");
        LibraryPointer? hostPointer = null;
        host.Message += message => { if (message.Type == "catalog-pointer" && message.Sender == guest.Identity.Peer) hostPointer = Wire.Read<LibraryPointer>(message.Data!); };
        await AwaitDirect(() => guest.Snapshot?.GuestPointers == true, "the host tells guests it draws their pointer");
        var directPointer = new LibraryPointer(.4, .6, "direct-video", .5, .25);
        guest.Send(new("catalog-pointer", Data: Wire.Serialize(directPointer)));
        await AwaitDirect(() => hostPointer == directPointer && host.Snapshot?.LibraryActivity?.View == directView, "the browsing guest's mouse reaches only the host, outside the room state");
        guest.Send(new("catalog-artwork", Number: 1003, Data: Wire.Serialize(new LibraryArtworkRequest("direct-video", "movie"))));
        await AwaitDirect(() => artworkParts.Values.Sum(part => part.Length) == artworkBytes.Length, "high-resolution artwork crosses the peer channel in bounded chunks");
        check(string.Concat(artworkParts.OrderBy(pair => pair.Key).Select(pair => pair.Value)) == artworkBytes, "artwork chunks reconstruct the original bytes without loss");
        guest.Send(new("catalog-watch", Number: 1004, Target: "direct-video"));
        await AwaitDirect(() => directStarted && guest.Snapshot?.Media?.Title == "Direct browsing fixture", "guest detail playback publishes the host video into the room");
        guest.Send(new("catalog-watch", Number: 1005, Target: "direct-video", Text: "resume"));
        await AwaitDirect(() => guest.Snapshot?.Playback?.PositionMs == 15000, "guest continue watching starts room playback at the host's saved position");
        guest.Send(new("catalog-release"));
        await AwaitDirect(() => host.Snapshot?.LibraryActivity is null, "leaving guest browsing releases its lock after playback starts");
        host.Send(new("catalog-permission", Number: 0));
        await AwaitDirect(() => guest.Snapshot?.LibraryBrowsing == false, "host revokes guest Home browsing over the peer connection");
        guest.Send(new("catalog-browse", Number: 1006, Data: Wire.Serialize(new LibraryBrowseRequest(Home: true))));
        await AwaitDirect(() => homeDenied, "guest Home requests are denied after host revocation");
        // The room's current video artwork stays available for the hero without library browsing; nothing else is.
        var sessionParts = new ConcurrentDictionary<long, ConcurrentDictionary<int, string>>();
        var sessionErrors = new ConcurrentBag<long>();
        guest.Message += message =>
        {
            if (message.Type == "session-artwork-chunk")
            { var part = Wire.Read<LibraryArtworkChunk>(message.Data!); sessionParts.GetOrAdd(message.Number, _ => new())[part.Index] = part.Data; }
            if (message.Type == "error" && message.Number < 0) sessionErrors.Add(message.Number);
        };
        host.SetSessionArtwork("Direct browsing fixture", video);
        guest.Send(new("session-artwork", Number: -2001, Text: "Direct browsing fixture"));
        await AwaitDirect(() => sessionParts.GetValueOrDefault(-2001)?.Values.Sum(part => part.Length) == artworkBytes.Length,
            "guests fetch the room video's artwork for the hero without library browsing");
        check(string.Concat(sessionParts[-2001].OrderBy(pair => pair.Key).Select(pair => pair.Value)) == artworkBytes && sessionErrors.IsEmpty, "hero artwork chunks reconstruct the host's artwork");
        guest.Send(new("session-artwork", Number: -2002, Text: "Some other title"));
        await AwaitDirect(() => sessionParts.GetValueOrDefault(-2002) is { Count: 1 } parts && parts[0] == "", "the host returns no artwork for titles the room is not watching");
        // Full HD copies are paced: only a window of chunks is in flight until the guest acknowledges them.
        var fullBytes = Convert.ToBase64String(Enumerable.Range(0, 600000).Select(index => (byte)(index * 7 % 253)).ToArray());
        host.FullHdArtwork = _ => fullBytes;
        var fullParts = new ConcurrentDictionary<int, string>();
        var acknowledge = false; var pacedOnly = true;
        guest.Message += message =>
        {
            if (message.Type != "session-artwork-chunk" || message.Number != -2003) return;
            var part = Wire.Read<LibraryArtworkChunk>(message.Data!); fullParts[part.Index] = part.Data;
            pacedOnly &= part.Paced && ArtworkTransfer.ValidChunk(part);
            if (acknowledge) guest.Send(new("artwork-ack", Number: message.Number));
        };
        // While the room wants playback and the guest has not loaded the video, the host keeps its upload for video.
        var declined = new ConcurrentBag<LibraryArtworkChunk>();
        guest.Message += message => { if (message.Type == "session-artwork-chunk" && message.Number == -2004) declined.Add(Wire.Read<LibraryArtworkChunk>(message.Data!)); };
        if (host.Snapshot?.Playback?.WantsPlayback == true)
        {
            guest.Send(new("session-artwork", Number: -2004, Text: "Direct browsing fixture", Data: "full"));
            await AwaitDirect(() => declined.Count == 1, "the host answers full HD requests while a guest is buffering");
            check(declined.Single() is { Paced: true, Count: 1, Data: "" }, "full HD artwork is declined while someone is still buffering");
        }
        host.Send(new("playback", Data: Wire.Serialize(new PlaybackState(0, host.Snapshot!.Media!.Id, false, 15000, 0))));
        await AwaitDirect(() => host.Snapshot?.Playback?.WantsPlayback == false, "pausing frees the host's upload for artwork");
        guest.Send(new("session-artwork", Number: -2003, Text: "Direct browsing fixture", Data: "full"));
        await AwaitDirect(() => fullParts.Count >= ArtworkTransfer.Window, "a full HD transfer starts with its first window of chunks");
        await Task.Delay(700);
        check(fullParts.Count == ArtworkTransfer.Window, "the host waits for acknowledgements before sending more full HD chunks");
        acknowledge = true;
        foreach (var _ in Enumerable.Range(0, ArtworkTransfer.Window)) guest.Send(new("artwork-ack", Number: -2003));
        await AwaitDirect(() => fullParts.Values.Sum(part => part.Length) == fullBytes.Length, "acknowledged full HD chunks complete the transfer");
        check(pacedOnly && string.Concat(fullParts.OrderBy(pair => pair.Key).Select(pair => pair.Value)) == fullBytes, "full HD chunks are paced, bounded and reconstruct the original bytes");
        check(sessionErrors.IsEmpty, "acknowledgements never count as rejected room commands");
        host.Send(new("last-session", Data: Wire.Serialize(new RoomSession("Direct browsing fixture", 15000, 60000, false, 1, ["Library Guest"], "Library Host", "direct-video"))));
        await AwaitDirect(() => guest.Snapshot?.LastSession is { Title: "Direct browsing fixture", LibraryId: null }, "the host's last session reaches guests without its library id");
        // The host's queues reach the guest over the peer connection in chunks, and a guest's queue edit reaches the host.
        var traffic = new ConcurrentQueue<Action>(); var assembler = new QueueStateAssembler();
        SharedQueues? received = null; QueueEdit? edit = null;
        guest.LibraryMessage += (id, message) => traffic.Enqueue(() => { if (message.Type == QueueSharing.StateMessage && assembler.Add(message) is { } state) received = state; });
        host.LibraryMessage += (id, message) => traffic.Enqueue(() => { if (message.Type == QueueSharing.EditMessage && id == guest.Identity.Peer) edit = Wire.Read<QueueEdit>(message.Data!); });
        async Task Wait(Func<bool> condition, string name)
        {
            var until = DateTime.UtcNow.AddSeconds(20);
            while (true)
            {
                while (traffic.TryDequeue(out var action)) action();
                if (condition()) { check(true, name); return; }
                if (DateTime.UtcNow > until) throw new Exception("Timeout: " + name);
                await Task.Delay(25);
            }
        }
        var episodes = Enumerable.Range(0, 1200).Select(i => new SharedQueueMedia("video-" + i, "Смешарики " + i, "Show", Series: "Смешарики", Season: 1, Episode: i + 1)).ToArray();
        var shared = new SharedQueues([new("evening", "Вечер", episodes.Select(item => item.Id).ToArray())], episodes, "evening", 3);
        var chunks = QueueSharing.Messages(1, shared);
        foreach (var chunk in chunks) host.SendLibrary(guest.Identity.Peer, chunk);
        await Wait(() => received is not null, $"the host's queues reach the guest in {chunks.Length} chunks over the peer connection");
        check(received!.Queues.Single().MediaIds.SequenceEqual(shared.Queues[0].MediaIds) && received.Media[5].Title == "Смешарики 5" && received.ActiveIndex == 3,
            "the guest rebuilds the host's queues exactly");
        guest.SendLibrary(host.Identity.Peer, new(QueueSharing.EditMessage, Data: Wire.Serialize(new QueueEdit("order", "evening", QueueSharing.Fingerprint(received.Queues[0].MediaIds), [1, 0]))));
        await Wait(() => edit is not null, "a guest's queue edit reaches the host over the peer connection");
        check(edit!.Order!.SequenceEqual([1, 0]) && edit.Fingerprint == QueueSharing.Fingerprint(shared.Queues[0].MediaIds), "the host receives the guest's edit intact");
        var previous = host.HostedMedia; bool missing = false;
        try { host.SetHostedFile(video + ".missing", "Missing"); } catch (FileNotFoundException) { missing = true; }
        check(missing && ReferenceEquals(previous, host.HostedMedia), "failed guest file preparation preserves current media");
        var identity = host.Identity!;
        var departures = new ConcurrentQueue<WireMessage>();
        guest.Message += message => { if (message.Type == "peer-left") departures.Enqueue(message); };
        await host.DisposeAsync();
        await AwaitDirect(() => guest.IsConnected && guest.Identity!.Host && guest.Snapshot?.People.Length == 1,
            "a member stays in the room and holds the streaming role after the streamer leaves");
        check(guest.Snapshot?.Media is null && guest.Snapshot?.Playback is null, "the streamer's departure clears its playback");
        check(departures.Count == 1 && departures.Single().Text == "Library Host", "the streamer's departure emits one named disconnect notification");
        await using var waiting = new RoomClient();
        await waiting.ConnectAsync(server, "Later member", identity.Room);
        await waiting.DirectControlsReady.WaitAsync(TimeSpan.FromSeconds(25));
        check(waiting.Snapshot?.People.Length == 2, "someone new enters and connects while the room's creator is away");
        await using var returning = new RoomClient();
        await returning.ConnectAsync(server, "Library Host", identity.Room, identity.HostKey);
        await returning.DirectControlsReady.WaitAsync(TimeSpan.FromSeconds(25));
        check(returning.Identity is { Owner: true, Host: false }, "the returning creator joins the others without taking the streaming role");
        await returning.StartStreamAsync(RoomClient.PrepareHostedFile(video, "Returned video"), false);
        await AwaitDirect(() => guest.Snapshot?.Media?.Title == "Returned video" && waiting.Snapshot?.Media?.Title == "Returned video" && !guest.Identity!.Host,
            "a video the returning creator starts reaches everyone, and the streaming role moves to them");
        await waiting.DisposeAsync();
        await AwaitDirect(() => departures.Any(m => m.Text == "Later member"), "members receive named notifications when another member disconnects");
        var transports = (System.Collections.IDictionary)typeof(RoomClient).GetField("peers", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!.GetValue(guest)!;
        ((IDisposable)transports[returning.Identity!.Peer]!).Dispose();
        await AwaitDirect(() => guest.IsConnected && !guest.DirectControlsReady.IsCompletedSuccessfully,
            "unexpected loss of the connection to the streamer leaves the viewer in the room while rebuilding it");
        await guest.DirectControlsReady.WaitAsync(TimeSpan.FromSeconds(30));
        check(guest.Snapshot?.Media?.Title == "Returned video", "a viewer automatically repairs a failed connection to the streamer without re-entering the room");

        // A video read that gets no answer while the streamer still answers on the control connection, as on a congested
        // relay, is asked again on the same connection. A second one in a row replaces the connection.
        var streamerTransports = (System.Collections.IDictionary)typeof(RoomClient).GetField("peers", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!.GetValue(returning)!;
        var link = (PeerTransport)transports[returning.Identity!.Peer]!;
        var serving = (PeerTransport)streamerTransports[guest.Identity!.Peer]!;
        link.RangeTimeout = TimeSpan.FromSeconds(2);
        var withheld = 0; var resolve = serving.ResolveMedia!;
        serving.ResolveMedia = id => resolve(id) is { } found ? new Withholding(found, () => Interlocked.Decrement(ref withheld) >= 0) : null;
        using var reading = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        var source = await guest.GetSourceAsync(guest.Snapshot!.Media!, reading.Token);
        var file = await File.ReadAllBytesAsync(video);
        Volatile.Write(ref withheld, 1);
        var once = await source.ReadAsync(0, 4096, reading.Token);
        check(once.AsSpan().SequenceEqual(file.AsSpan(0, 4096)) && ReferenceEquals(transports[returning.Identity.Peer], link) && guest.DirectControlsReady.IsCompletedSuccessfully,
            "a video read that gets no answer while the streamer still answers is asked again on the same connection");
        check(PlaybackDiagnostics.Recent().Any(line => line.Contains("\"kind\":\"media-range-slow\"")) && !PlaybackDiagnostics.Recent().Any(line => line.Contains("A video read got no answer")),
            "the slow read is logged and the connection is kept");
        Volatile.Write(ref withheld, 2);
        var twice = await source.ReadAsync(4096, 4096, reading.Token);
        check(twice.AsSpan().SequenceEqual(file.AsSpan(4096, 4096)) && !ReferenceEquals(transports[returning.Identity.Peer], link),
            "a video read that gets no answer twice replaces the connection, which then delivers it");
        check(PlaybackDiagnostics.Recent().Any(line => line.Contains("\"kind\":\"peer-departed\"") && line.Contains("A video read got no answer")),
            "the connection's departure says a video read got no answer");
    }

    // Someone who isn't streaming shares their library too. The streamer and a third member browse it directly, one at a
    // time, and a title picked there makes its owner the streamer.
    public static async Task RunMemberLibrary(string server, string video, Action<bool, string> check)
    {
        var ownerStore = new LibraryStore(Path.Combine(Path.GetDirectoryName(Path.GetFullPath(video))!, "member-library-" + Guid.NewGuid().ToString("N")));
        await using var streamer = new RoomClient(); await using var owner = new RoomClient(ownerStore); await using var third = new RoomClient();
        await streamer.ConnectAsync(server, "Streamer", persistent: true);
        await owner.ConnectAsync(server, "Owner", streamer.Identity!.Room); await third.ConnectAsync(server, "Third", streamer.Identity.Room);
        async Task Until(Func<bool> condition, string name)
        {
            var deadline = DateTime.UtcNow.AddSeconds(25);
            while (!condition() && DateTime.UtcNow < deadline) await Task.Delay(20);
            check(condition(), name);
        }
        var ownerId = owner.Identity!.Peer;
        await Until(() => streamer.IsLinked(ownerId) && third.IsLinked(ownerId) && owner.IsLinked(third.Identity!.Peer) && streamer.LibraryOf(ownerId) is { Browsing: false },
            "every member hears whether someone else's library is shared, and it starts unshared");
        owner.SetHostedLibrary([new MediaItem("owner-video", video, "Owner's film", "Movie", 2012)]);
        var pages = new ConcurrentDictionary<(string Client, long Number), WireMessage>();
        var started = new ConcurrentBag<string>();
        void Listen(RoomClient client, string name) => client.Message += message =>
        {
            if (message.Type is "catalog-page" or "catalog-error" && message.Sender == ownerId) pages[(name, message.Number)] = message;
            if (message.Type == "catalog-started" && message.Sender == ownerId) started.Add(name);
        };
        Listen(streamer, "streamer"); Listen(third, "third");
        streamer.SendCatalog(ownerId, new("catalog-browse", Number: 4001, Data: Wire.Serialize(new LibraryBrowseRequest())));
        await Until(() => pages.ContainsKey(("streamer", 4001)), "a library that isn't shared answers a browse");
        check(pages[("streamer", 4001)].Type == "catalog-error" && owner.OwnLibrary.Activity is null, "a library that isn't shared turns browsing down");
        // A streamer from before catalog-share answers it with a room error, so it is told only once its room state says it
        // takes it. Here the owner takes the streamer for one from 0.3.180, which says only 3.
        var features = typeof(RoomClient).GetField("hostFeatures", System.Reflection.BindingFlags.Instance | System.Reflection.BindingFlags.NonPublic)!;
        check(((int)features.GetValue(owner)! & 4) != 0, "a streamer says it takes members' library state");
        var ownerErrors = new ConcurrentBag<WireMessage>(); owner.Message += message => { if (message.Type == "error") ownerErrors.Add(message); };
        features.SetValue(owner, 3);
        owner.ShareLibrary(true);
        await Until(() => third.LibraryOf(ownerId) is { Browsing: true }, "the others who aren't streaming hear at once");
        await Task.Delay(800);
        check(streamer.LibraryOf(ownerId) is { Browsing: false }, "a streamer whose state doesn't say it takes library state isn't sent it");
        // The streamer's next state says it does: it hears then.
        streamer.ShareLibrary(true); streamer.ShareLibrary(false);
        await Until(() => streamer.LibraryOf(ownerId) is { Browsing: true, Activity: null } && third.LibraryOf(ownerId) is { Browsing: true } && owner.Identity!.Host == false,
            "a member who isn't streaming shares their library with the room");
        check(ownerErrors.IsEmpty, "sharing raises no room error");
        check(ownerStore.Setting("room:" + owner.ServerAddress + ":" + owner.Identity!.Room.ToUpperInvariant() + ":libraryBrowsing") == "true", "sharing is remembered for the room");
        streamer.SendCatalog(ownerId, new("catalog-browse", Number: 4002, Data: Wire.Serialize(new LibraryBrowseRequest())));
        await Until(() => pages.TryGetValue(("streamer", 4002), out var page) && page.Type == "catalog-page", "the streamer browses the library of someone who isn't streaming");
        check(Wire.Read<LibraryBrowsePage>(pages[("streamer", 4002)].Data!).Entries.Single().Id == "owner-video" && !pages[("streamer", 4002)].Data!.Contains(video.Replace("\\", "\\\\")),
            "the page lists the owner's titles without their file paths");
        await Until(() => owner.OwnLibrary.Activity?.Peer == streamer.Identity!.Peer && third.LibraryOf(ownerId)?.Activity?.Name == "Streamer" && streamer.Snapshot?.LibraryActivity is null,
            "everyone sees who is browsing that library, and the streamer's own stays free");
        third.SendCatalog(ownerId, new("catalog-browse", Number: 4003, Data: Wire.Serialize(new LibraryBrowseRequest())));
        await Until(() => pages.ContainsKey(("third", 4003)), "a second person asks for the same library");
        check(pages[("third", 4003)] is { Type: "catalog-error" } busy && busy.Text!.Contains("Someone else is browsing"), "one person browses a library at a time");
        streamer.SendCatalog(ownerId, new("catalog-release"));
        await Until(() => third.LibraryOf(ownerId) is { Activity: null } && owner.OwnLibrary.Activity is null, "leaving a library frees it for the next person");
        third.SendCatalog(ownerId, new("catalog-browse", Number: 4004, Data: Wire.Serialize(new LibraryBrowseRequest())));
        await Until(() => pages.TryGetValue(("third", 4004), out var page) && page.Type == "catalog-page", "the next person browses it");
        third.SendCatalog(ownerId, new("catalog-watch", Number: 4005, Target: "owner-video"));
        await Until(() => started.Contains("third") && owner.Identity!.Host && streamer.Snapshot?.Media?.Title == "Owner's film" && third.Snapshot?.Media?.Title == "Owner's film",
            "a title picked in someone's library makes them the streamer and plays it for everyone");
        check(!streamer.Identity!.Host && owner.OwnLibrary is { Browsing: true }, "the library stays shared when its owner takes the streaming role");
        owner.ShareLibrary(false);
        await Until(() => third.LibraryOf(ownerId) is { Browsing: false, Activity: null } && third.Snapshot?.LibraryBrowsing == false, "turning sharing off ends the session in progress, for apps that read it from the room's state too");
        await owner.DisposeAsync();
        await Until(() => streamer.LibraryOf(ownerId) is null, "someone who left is no longer listed as sharing");
    }

    // Holds back the reads it is told to, until the reader gives up on them.
    private sealed class Withholding(IMediaSource source, Func<bool> withhold) : IMediaSource
    {
        public SharedMedia Media => source.Media;
        public async Task<byte[]> ReadAsync(long offset, int count, CancellationToken ct)
        {
            if (withhold()) await Task.Delay(TimeSpan.FromSeconds(30), ct);
            return await source.ReadAsync(offset, count, ct);
        }
    }
}
