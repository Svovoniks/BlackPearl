namespace BlackPearl.Core;
public sealed partial class RoomClient
{
    // Only the library's owner draws the browsing person's pointer, so it stays out of what everyone else receives. No data hides it.
    // Late, excess, or malformed moves are dropped without an error; the next move replaces them.
    private void ReceivePointer(string sender, WireMessage message)
    {
        if (!library.AcceptsPointer(sender, clock.Now)) return;
        LibraryPointer? pointer = null;
        try { pointer = message.Data is null ? null : Wire.Read<LibraryPointer>(message.Data); }
        catch (System.Text.Json.JsonException) { return; }
        if (pointer is null || pointer.Valid()) Message?.Invoke(new("catalog-pointer", Sender: sender, Data: pointer is null ? null : Wire.Serialize(pointer)));
    }
    // Someone else in the room looking through this member's library, whoever streams.
    private void HandleLibraryRequest(string sender, WireMessage message)
    {
        var now = clock.Now;
        // Publish lease expiry even when the following request is turned down.
        if (library.Expire(now)) PublishLibrary();
        LibraryBrowseRequest? browse = null;
        if (message.Type == "catalog-browse")
        {
            try
            {
                browse = Wire.Read<LibraryBrowseRequest>(message.Data ?? "{}");
                if (browse.Query is null || browse.Query.Length > 100 || browse.Category is < 0 or > 3 || browse.Page is < 0 or > 100000 || browse.ParentId?.Length > 128)
                    throw new InvalidDataException("Invalid library search");
            }
            catch (Exception ex) when (ex is InvalidDataException or System.Text.Json.JsonException)
            { SendPeer(sender, new("catalog-error", Number: message.Number, Text: "Invalid library search.")); return; }
        }
        if (!library.Apply(sender, message, now))
        {
            if (!Admitted(sender)) return;
            SendPeer(sender, new("catalog-error", Number: message.Number,
                Text: !library.Browsing ? "They have turned off library sharing." : library.Activity is { } other && other.Peer != sender ? "Someone else is browsing. Try again when they finish." : "Library browsing ended. Try again."));
            return;
        }
        PublishLibrary();
        if (HandleLibraryInteraction(sender, message)) return;
        if (browse is not null)
        {
            var (source, thumbnail, store) = (Volatile.Read(ref hostedLibrary), LibraryThumbnail, settings);
            // Thumbnails and watch progress read files and SQLite; build the page off the control loop.
            if (!Offload(() => SharedLibrary.Browse(source, browse, thumbnail, browse.Home || browse.Unwatched ? store?.PlaybackSettings() : null), page =>
            {
                if (!negotiated.ContainsKey(sender)) return;
                if (!library.Browsing || library.Activity?.Peer != sender)
                { SendPeer(sender, new("catalog-error", Number: message.Number, Text: "Library browsing ended. Try again.")); return; }
                library.Describe(page.Location, browse.Query, clock.Now);
                PublishLibrary();
                SendPeer(sender, new("catalog-page", Number: message.Number, Data: Wire.Serialize(page)));
            }, ex =>
            {
                PlaybackDiagnostics.Record("library-interaction-error", new { room = diagnosticId, command = message.Type, error = ex.GetType().Name });
                if (negotiated.ContainsKey(sender))
                    SendPeer(sender, new("catalog-error", Number: message.Number, Text: ex is InvalidDataException ? ex.Message : "Their library could not be loaded."));
            }))
                SendPeer(sender, new("catalog-error", Number: message.Number, Text: "Their app is busy. Try again shortly."));
            return;
        }
        if (message.Type != "catalog-view") return;
        if (message.Data is not null)
        {
            try
            {
                var location = Wire.Read<LibraryBrowseRequest>(message.Data);
                var cached = SharedLibrary.Browse(Volatile.Read(ref hostedLibrary), location);
                library.Describe(cached.Location, location.Query, clock.Now);
                PublishLibrary();
            }
            catch (Exception ex) when (ex is InvalidDataException or System.Text.Json.JsonException)
            { PlaybackDiagnostics.Failed("catalog-view-rejected", ex, new { room = diagnosticId }); }
            return;
        }
        var entry = Volatile.Read(ref hostedLibrary).FirstOrDefault(x => x.Id == message.Target && x.Available && !x.IsVirtual && !x.IsExtra);
        if (entry is not null)
        {
            var title = entry.Series is null ? entry.Title : entry.Caption + " · " + entry.EpisodeDisplayTitle;
            library.Describe(title[..Math.Min(240, title.Length)], "", clock.Now);
            PublishLibrary();
        }
    }
    private bool HandleLibraryInteraction(string sender, WireMessage message)
    {
        if (message.Type is not ("catalog-follow" or "catalog-artwork" or "catalog-watch" or "catalog-draw")) return false;
        void Fail(Exception ex, string fallback)
        {
            PlaybackDiagnostics.Record("library-interaction-error", new { room = diagnosticId, command = message.Type, error = ex.GetType().Name });
            // Host file system errors can name local paths; only validation messages cross the peer connection.
            if (negotiated.ContainsKey(sender)) SendPeer(sender, new("catalog-error", Number: message.Number, Text: ex is InvalidDataException or System.Text.Json.JsonException ? ex.Message : fallback));
        }
        try
        {
            var source = Volatile.Read(ref hostedLibrary);
            if (message.Type == "catalog-follow")
            {
                var view = Wire.Read<LibraryBrowseView>(message.Data!);
                if (view.Browse is null) throw new InvalidDataException("Missing browse location");
                var page = SharedLibrary.Browse(source, view.Browse);
                foreach (var id in new[] { view.SelectedId, view.HoveredId }.OfType<string>())
                    if (!source.Any(item => item.Id == id && item.Available && !item.IsVirtual && !item.IsExtra)) throw new InvalidDataException("Title is no longer shared");
                library.Describe(page.Location, view.Browse.Query, clock.Now);
                library.DescribeView(view, clock.Now); PublishLibrary();
            }
            else if (message.Type == "catalog-draw")
            {
                var request = Wire.Read<LibraryDrawRequest>(message.Data ?? "{}");
                var (thumbnail, store) = (LibraryThumbnail, settings);
                // Watch progress reads SQLite and thumbnails read files; draw off the control loop.
                if (!Offload(() => SharedLibrary.Draw(source, request, thumbnail, store?.PlaybackSettings()), draw =>
                {
                    if (!library.Browsing || library.Activity?.Peer != sender) throw new InvalidDataException("Library browsing ended. Try again.");
                    SendPeer(sender, new("catalog-drawn", Number: message.Number, Data: Wire.Serialize(draw)));
                }, ex => Fail(ex, "Their library could not be loaded."))) Fail(new IOException("Library work queue is full"), "Their app is busy. Try again shortly.");
            }
            else if (message.Type == "catalog-artwork")
            {
                var request = Wire.Read<LibraryArtworkRequest>(message.Data!);
                if (string.IsNullOrEmpty(request.Id) || request.Id.Length > 128 || request.Level is not ("movie" or "series" or "season" or "episode")) throw new InvalidDataException("Invalid artwork request");
                // Whoever streams keeps its upload for the video while someone is still loading it.
                var fullHd = request.FullHd && coordinator?.AnyoneBuffering != true && FullHdArtwork is not null;
                var artwork = fullHd ? FullHdArtwork : LibraryArtwork;
                var key = request.Id + ":" + request.Level + ":" + request.Season;
                if (request.FullHd && !fullHd) { SendArtwork(sender, "catalog-artwork-chunk", message.Number, key, "", true); return true; }
                // Artwork decoding reads files; keep the control loop responsive for clock and state replies.
                if (!Offload(() => artwork?.Invoke(SharedLibrary.ArtworkPath(source, request)) ?? "",
                    data => SendArtwork(sender, "catalog-artwork-chunk", message.Number, key, data, request.FullHd),
                    ex => Fail(ex, "Artwork is unavailable."))) Fail(new IOException("Library work queue is full"), "Their app is busy. Try again shortly.");
            }
            else
            {
                var item = source.FirstOrDefault(x => x.Id == message.Target && x.Available && !x.IsVirtual && !x.IsExtra)
                    ?? throw new InvalidDataException("This video is no longer available.");
                var store = settings;
                // Opening the file can block on slow or network storage.
                if (!Offload(() =>
                {
                    // A watched video picks up where its rewatch is, as the host's own Continue watching does.
                    var resume = message.Text == "resume" && store is not null
                        ? LibraryWatchProgress.Resume(store.Setting, item.Id, store.Setting("watched:" + item.Id) == "true") : 0;
                    return (Selection: PrepareHostedFile(item.Path, item.EpisodeDisplayTitle), Resume: resume);
                }, prepared =>
                {
                    if (!library.Browsing || library.Activity?.Peer != sender || !negotiated.ContainsKey(sender))
                        throw new InvalidDataException("Library browsing ended before the video opened.");
                    void Started()
                    {
                        Message?.Invoke(new("catalog-started", Target: item.Id));
                        if (negotiated.ContainsKey(sender)) SendPeer(sender, new("catalog-started", Target: item.Id));
                    }
                    if (Identity?.Host == true) { PublishHostedFile(prepared.Selection, true, prepared.Resume); Started(); return; }
                    // Only whoever streams plays a video for the room: this member takes the role with it, as when it starts one itself.
                    var claimed = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
                    QueueDiscovery(new("claim"));
                    lock (pendingStreams) pendingStreams.Add((claimed, prepared.Selection, true, prepared.Resume));
                    _ = AnnounceClaimed();
                    async Task AnnounceClaimed()
                    {
                        Action result;
                        try { await WaitForRole(claimed, lifetime.Token); result = Started; }
                        catch (Exception ex) when (ex is IOException or InvalidDataException) { result = () => Fail(ex, "That video could not be started."); }
                        catch (OperationCanceledException) { return; }
                        Post(new("completed", Then: result));
                    }
                }, ex => Fail(ex, "That video could not be opened."))) Fail(new IOException("Library work queue is full"), "Their app is busy. Try again shortly.");
            }
        }
        catch (Exception ex) when (ex is IOException or InvalidDataException or System.Text.Json.JsonException or ArgumentException or UnauthorizedAccessException)
        { Fail(ex, "That library request could not be completed."); }
        return true;
    }
    // Replies with chunks keyed by title; one empty chunk means the host has no artwork for that title.
    // Data "full" asks for the full HD copy, which the host declines while someone is buffering.
    private void SendSessionArtwork(string sender, WireMessage message)
    {
        var title = message.Text ?? "";
        var full = message.Data == "full";
        var current = Volatile.Read(ref sessionArtwork);
        var artwork = full ? FullHdArtwork : LibraryArtwork;
        if (title.Length is 0 or > 300 || current is null || current.Title != title || current.Path is null || artwork is null || full && coordinator!.AnyoneBuffering)
        { SendArtwork(sender, "session-artwork-chunk", message.Number, title, "", full); return; }
        // Artwork decoding reads files; keep the control loop responsive for clock and state replies.
        if (!Offload(() => artwork(current.Path) ?? "", data => SendArtwork(sender, "session-artwork-chunk", message.Number, title, data, full),
            _ => SendArtwork(sender, "session-artwork-chunk", message.Number, title, "", full)))
            SendArtwork(sender, "session-artwork-chunk", message.Number, title, "", full);
    }

    private sealed class ArtworkUpload(string type, long number, string key, string data, int count)
    {
        public string Type { get; } = type; public long Number { get; } = number; public string Key { get; } = key;
        public string Data { get; } = data; public int Count { get; } = count;
        public int Next { get; set; }
        public long Touched { get; set; } = Environment.TickCount64;
    }
    private readonly Dictionary<string, List<ArtworkUpload>> artworkTransfers = [];
    private void SendArtwork(string sender, string type, long number, string key, string data, bool paced)
    {
        if (!negotiated.ContainsKey(sender)) return;
        var (size, limit) = paced ? (ArtworkTransfer.PacedChunkSize, ArtworkTransfer.PacedMaxChunks) : (ArtworkTransfer.ChunkSize, ArtworkTransfer.MaxChunks);
        if (data.Length > size * limit) data = "";
        var count = Math.Max(1, (data.Length + size - 1) / size);
        if (!paced) { for (var index = 0; index < count; index++) SendArtworkChunk(sender, type, number, key, data, index, count, size, false); return; }
        var upload = new ArtworkUpload(type, number, key, data, count);
        if (count > ArtworkTransfer.Window)
        {
            // Each guest gets at most two paced transfers; abandoned ones expire.
            var uploads = artworkTransfers.TryGetValue(sender, out var list) ? list : artworkTransfers[sender] = [];
            uploads.RemoveAll(x => Environment.TickCount64 - x.Touched > 30000 || x.Number == number);
            if (uploads.Count >= 2) uploads.RemoveAt(0);
            uploads.Add(upload);
        }
        for (var index = 0; index < Math.Min(count, ArtworkTransfer.Window); index++) SendNextArtwork(sender, upload);
    }
    private void ContinueArtwork(string sender, long number)
    {
        if (!artworkTransfers.TryGetValue(sender, out var uploads) || uploads.FirstOrDefault(x => x.Number == number) is not { } upload) return;
        upload.Touched = Environment.TickCount64;
        SendNextArtwork(sender, upload);
        if (upload.Next >= upload.Count) uploads.Remove(upload);
        if (uploads.Count == 0) artworkTransfers.Remove(sender);
    }
    private void SendNextArtwork(string sender, ArtworkUpload upload)
    {
        if (upload.Next >= upload.Count) return;
        SendArtworkChunk(sender, upload.Type, upload.Number, upload.Key, upload.Data, upload.Next++, upload.Count, ArtworkTransfer.PacedChunkSize, true);
    }
    private void SendArtworkChunk(string sender, string type, long number, string key, string data, int index, int count, int size, bool paced) =>
        SendPeer(sender, new(type, Number: number, Data: Wire.Serialize(new LibraryArtworkChunk(key, index, count,
            data.Substring(Math.Min(data.Length, index * size), Math.Clamp(data.Length - index * size, 0, size)), paced))));
}
