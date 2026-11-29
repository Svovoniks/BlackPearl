using System.IO;
using System.Windows;
using System.Windows.Media.Imaging;
using BlackPearl.Core;

namespace BlackPearl.Desktop;

// A viewer moving from the file it plays to a converted stream of it, when whoever plays it chooses a lower quality.
// Opening the stream at once stopped this viewer's picture for 3 to 4 seconds while its first pieces converted, and
// paused the room for everyone meanwhile. Instead, the file goes on playing while the pieces of the next few seconds are
// fetched, and the player changes over where a piece begins. Every piece begins with a keyframe at its own time, so the
// player starts exactly there, at the room's position: the last picture holds for under half a second, and nobody else
// waits.
public partial class MainWindow
{
    // The stream being prepared, and a stream the switch gave up on at one revision of the room's playback: the file then
    // plays on, until a seek or another change of the playback tries again.
    private PreparedSwitch? streamSwitch;
    private (string Stream, long Revision)? streamSwitchSkipped;
    // How long the change takes, from taking the held picture to the next source's first; learned from each switch.
    private long switchLeadMs = 400, switchStartedAt, heldFrameSince;
    // The pieces around the moment of the change are fetched within this time, or the stream is opened as before.
    private const int SwitchPrepareMs = 30000;
    // The free space the switch's piece store keeps on its drive; the checks raise it to have every piece turned down.
    private long switchReserveBytes = StreamCache.ReserveBytes;

    private sealed class PreparedSwitch(RoomStream stream, SharedMedia media, RoomClient client, int generation)
    {
        public RoomStream Stream { get; } = stream;
        public SharedMedia Media { get; } = media;
        public RoomClient Client { get; } = client;
        public int Generation { get; } = generation;
        public readonly CancellationTokenSource Cancellation = new();
        // Ends the wait for pieces, so the stream is opened as before: when the time for the switch is up, or when the file
        // stalls meanwhile. A piece still converting is asked for until it is ready, which held the switch past its time.
        public readonly CancellationTokenSource GiveUp = new();
        public string? GaveUp;
        // A store of its own, or null where the pieces kept for this stream are used again.
        public SegmentStore? Store;
        public RemoteStream? Remote;
        public MediaBridge? Bridge;
        public Uri? Url;
        // Where the player starts in the stream: the start of a piece, or a paused position.
        public long StartMs;
        public bool Paused;
        // Taken by LoadRoomMedia, which then owns the store, the stream and the bridge, or let go of.
        public bool Settled;
    }

    // Called with each room snapshot that offers a viewer another stream than the one it plays. True while that stream
    // is switched to in the background, or when the switch was given up for this video: it is then not opened again.
    private bool SwitchesToStreamSmoothly(RoomClient client, RoomSnapshot snapshot)
    {
        var offered = snapshot.Media is { } media && snapshot.Stream is { } stream && stream.MediaId == media.Id ? stream : null;
        if (streamSwitch is { } pending && pending.Client != client) CancelStreamSwitch();
        if (offered is null || client.Identity?.Host == true) return false;
        if (streamSwitch?.Stream.Id == offered.Id) return true;
        if (streamSwitchSkipped is { } skipped && skipped.Stream == offered.Id && skipped.Revision == target?.Revision) return true;
        streamSwitchSkipped = null;
        // Only the file, already playing here or paused, changes over; a video still opening opens the stream instead. Another
        // converted stream is reopened as before: the streamer stops converting the old one, which soon runs out.
        if (loadedStream is not null || offered.Preparing || offered.Segments <= 0 || !ready || player is null || nativeStopCount > 0 || audioPlayback || snapshot.Media!.Id != loadedMedia ||
            loadedStream == offered.Id || target?.MediaId != offered.MediaId ||
            player.State is LibVLCSharp.Shared.VLCState.Error or LibVLCSharp.Shared.VLCState.Ended or LibVLCSharp.Shared.VLCState.Stopped) return false;
        var prepared = new PreparedSwitch(offered, snapshot.Media, client, loadGeneration);
        streamSwitch = prepared;
        _ = Guard(() => PrepareStreamSwitch(prepared));
        return true;
    }

    // A switch to a stream the room no longer offers, or for another video, ends.
    private void DropStaleStreamSwitch(RoomSnapshot snapshot)
    {
        if (streamSwitch is { } pending && (snapshot.Stream?.Id != pending.Stream.Id || snapshot.Media?.Id != pending.Media.Id)) CancelStreamSwitch();
    }

    // The file stopped for want of data while the switch was being prepared, as when its pieces and the file share a slow
    // connection: the room waits for this viewer anyway, so the stream is opened now rather than when the switch is ready.
    // Fetching pieces beside the stalled file paused the room again and again for 85 seconds on 2026-11-29.
    private void FileStalledDuringSwitch()
    {
        if (streamSwitch is not { Settled: false } pending || pending.GiveUp.IsCancellationRequested) return;
        pending.GaveUp = "file stalled";
        pending.GiveUp.Cancel();
    }

    private void CancelStreamSwitch()
    {
        if (streamSwitch is not { } pending) return;
        streamSwitch = null;
        pending.Cancellation.Cancel();
        ReleasePrepared(pending);
    }

    private static void ReleasePrepared(PreparedSwitch prepared)
    {
        if (prepared.Settled) return;
        prepared.Settled = true;
        prepared.Remote?.Dispose();
        var bridge = prepared.Bridge; var store = prepared.Store;
        _ = Task.Run(async () =>
        {
            if (bridge is not null) await bridge.DisposeAsync();
            store?.Dispose();
        });
    }

    private bool SwitchCurrent(PreparedSwitch prepared) =>
        streamSwitch == prepared && !prepared.Cancellation.IsCancellationRequested && room == prepared.Client && prepared.Client.IsConnected &&
        prepared.Client.Identity?.Host != true && loadGeneration == prepared.Generation && loadedMedia == prepared.Media.Id && ready &&
        prepared.Client.Snapshot?.Stream?.Id == prepared.Stream.Id;

    private async Task PrepareStreamSwitch(PreparedSwitch prepared)
    {
        var stream = prepared.Stream; var token = prepared.Cancellation.Token; var client = prepared.Client;
        var began = Environment.TickCount64;
        using var deadline = prepared.GiveUp.Token.Register(() => prepared.GaveUp ??= "too slow");
        prepared.GiveUp.CancelAfter(SwitchPrepareMs);
        using var fetching = CancellationTokenSource.CreateLinkedTokenSource(token, prepared.GiveUp.Token);
        PlaybackDiagnostics.Record("stream-switch", new { state = "preparing", quality = stream.Quality });
        try
        {
            // The pieces already downloaded for this stream, as after a reconnect, are used again.
            var kept = streamPieces is { } held && held.StreamId == stream.Id && held.Store.Segments == stream.Segments ? held.Store : null;
            if (kept is null) prepared.Store = SegmentStore.TryCreate(StreamCacheDirectory, stream.Segments, switchReserveBytes);
            var store = kept ?? prepared.Store;
            prepared.Remote = new RemoteStream(stream, (resource, offset, count, ct) => client.ReadStreamAsync(stream, resource, offset, count, ct), store);
            prepared.Bridge = new MediaBridge();
            prepared.Url = await prepared.Bridge.StartAsync(prepared.Remote);
            // A piece read for this switch is held even where the store turned it down, as on a nearly full disk: the stream
            // then keeps the last few in memory, and asking for it again would return at once, round and round.
            var fetched = new HashSet<int>();
            bool Held(int index) => index >= stream.Segments || fetched.Contains(index) || store?.Has(index) == true;
            async Task Fetch(params int[] indexes)
            {
                foreach (var index in indexes)
                    if (!Held(index)) { await prepared.Remote!.SegmentAsync(index, fetching.Token); fetched.Add(index); }
            }
            while (true)
            {
                if (!SwitchCurrent(prepared)) return;
                if (prepared.GiveUp.IsCancellationRequested)
                {
                    // Conversion does not keep up with the room, or the file stalled: the stream is opened as before, and the
                    // room waits for it.
                    PlaybackDiagnostics.Record("stream-switch", new { state = prepared.GaveUp ?? "too slow", elapsedMs = Environment.TickCount64 - began });
                    streamSwitch = null; ReleasePrepared(prepared);
                    await LoadRoomMedia(prepared.Media);
                    return;
                }
                if (target is not { } state || state.MediaId != prepared.Media.Id) return;
                var position = SyncMath.TargetPosition(state, client.ServerNowMs);
                // The player reads a stream's first piece when it opens it, before it goes to the start time. That piece is asked
                // for first, so the converter goes on from the piece of the change to the next ones without starting over.
                if (!state.Playing)
                {
                    var at = (int)Math.Clamp(position / stream.SegmentMs, 0, stream.Segments - 1);
                    if (!Held(at) || !Held(0)) { await FetchSafely(() => Fetch(0, at)); continue; }
                    prepared.StartMs = position; prepared.Paused = true;
                    break;
                }
                // The next piece the change can reach before it begins, with a margin for this thread's timers.
                var next = (int)((position + switchLeadMs + 250 + stream.SegmentMs - 1) / stream.SegmentMs);
                if (next >= stream.Segments)
                {
                    // The video ends before another piece of the stream begins: it ends as it plays.
                    PlaybackDiagnostics.Record("stream-switch", new { state = "near the end" });
                    streamSwitchSkipped = (stream.Id, state.Revision);
                    return;
                }
                if (!Held(next) || !Held(next + 1) || !Held(0)) { await FetchSafely(() => Fetch(0, next, next + 1)); continue; }
                var boundary = (long)next * stream.SegmentMs;
                // Waits for the moment the change begins. A pause, a seek or any other change of the room's playback plans again.
                var revision = state.Revision;
                while (SwitchCurrent(prepared) && !prepared.GiveUp.IsCancellationRequested && target is { } waiting && waiting.Revision == revision &&
                    SyncMath.TargetPosition(waiting, client.ServerNowMs) is var now && now < boundary - switchLeadMs)
                    await Task.Delay((int)Math.Clamp(boundary - switchLeadMs - now, 1, 100), token);
                if (!SwitchCurrent(prepared) || prepared.GiveUp.IsCancellationRequested || target is not { } current || current.Revision != revision) continue;
                // This thread was held up past the moment: the next piece is aimed for instead.
                if (SyncMath.TargetPosition(current, client.ServerNowMs) > boundary - switchLeadMs / 2) continue;
                prepared.StartMs = boundary;
                break;
            }
            PlaybackDiagnostics.Record("stream-switch", new { state = "ready", prepareMs = Environment.TickCount64 - began, start = prepared.StartMs, paused = prepared.Paused, leadMs = switchLeadMs });
            switchStartedAt = Environment.TickCount64;
            await HoldVideoFrame(prepared.Paused);
            if (!SwitchCurrent(prepared)) { ReleaseHeldFrame(); return; }
            await LoadRoomMedia(prepared.Media, prepared);
        }
        catch (OperationCanceledException) when (token.IsCancellationRequested) { }
        finally
        {
            if (streamSwitch == prepared) streamSwitch = null;
            ReleasePrepared(prepared);
        }

        // A piece that could not be read is asked for again; a stream the room no longer offers ends the switch above.
        async Task FetchSafely(Func<Task> fetch)
        {
            try { await fetch(); }
            // Given up on: the loop opens the stream as before.
            catch (OperationCanceledException) when (prepared.GiveUp.IsCancellationRequested && !token.IsCancellationRequested) { }
            catch (Exception ex) when (ex is IOException or InvalidDataException or TimeoutException && !token.IsCancellationRequested)
            {
                PlaybackDiagnostics.Record("stream-switch", new { state = "piece failed", error = ex.GetType().Name });
                await Task.Delay(1000, token);
            }
        }
    }

    // Between closing one source and the first picture of the next, the player shows nothing: a black flash. The last
    // picture is shown over it meanwhile.
    private async Task HoldVideoFrame(bool paused)
    {
        if (player is not { } native || VideoFrame.ActualWidth < 1) return;
        var path = Path.Combine(StreamCacheDirectory, "held-frame-" + Guid.NewGuid().ToString("N") + ".png");
        var width = (uint)Math.Clamp(VideoFrame.ActualWidth * System.Windows.Media.VisualTreeHelper.GetDpi(VideoFrame).DpiScaleX, 64, 1920);
        void Delete() { try { File.Delete(path); } catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { } }
        try
        {
            Directory.CreateDirectory(StreamCacheDirectory);
            // libVLC takes the next picture it shows, and a paused player shows none: it then gives up after half a second.
            var taken = Task.Run(() => native.TakeSnapshot(0, path, width, 0));
            if (await Task.WhenAny(taken, Task.Delay(paused ? 700 : 250)) != taken || !await taken)
            {
                // The file is removed once libVLC is done with it.
                _ = taken.ContinueWith(_ => Delete(), TaskScheduler.Default);
                PlaybackDiagnostics.Record("stream-switch", new { state = "no held picture", error = "timeout" });
                return;
            }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException)
        {
            PlaybackDiagnostics.Record("stream-switch", new { state = "no held picture", error = ex.GetType().Name });
            return;
        }
        try
        {
            var picture = await Task.Run(() =>
            {
                var image = new BitmapImage();
                image.BeginInit(); image.CacheOption = BitmapCacheOption.OnLoad; image.UriSource = new Uri(path); image.EndInit(); image.Freeze();
                return image;
            });
            HeldFrame.Source = picture; HeldFrame.Visibility = Visibility.Visible;
            heldFrameSince = Environment.TickCount64;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or NotSupportedException or FileFormatException or
            System.Runtime.InteropServices.COMException or InvalidOperationException)
        {
            PlaybackDiagnostics.Record("stream-switch", new { state = "no held picture", error = ex.GetType().Name });
        }
        finally { _ = Task.Run(Delete); }
    }

    // A video output started: from libVLC's thread, with the first picture of a source.
    private void VideoOutputStarted()
    {
        if (heldFrameSince == 0) return;
        var since = heldFrameSince; var shown = Environment.TickCount64;
        // The output starts with the first picture, which is drawn a frame or two later.
        _ = Task.Delay(80).ContinueWith(_ => Dispatcher.BeginInvoke(() =>
        {
            if (heldFrameSince != since) return;
            if (switchStartedAt > 0)
            {
                var took = shown - switchStartedAt; switchStartedAt = 0;
                switchLeadMs = Math.Clamp((switchLeadMs + took) / 2, 250, 1500);
                PlaybackDiagnostics.Record("stream-switch", new { state = "shown", tookMs = took, leadMs = switchLeadMs });
            }
            ReleaseHeldFrame();
        }), TaskScheduler.Default);
    }

    private void ReleaseHeldFrame()
    {
        heldFrameSince = 0;
        if (HeldFrame.Visibility == Visibility.Visible) HeldFrame.Visibility = Visibility.Collapsed;
        HeldFrame.Source = null;
    }

    // Runs with every playback tick: a picture held for a source that never showed one is let go.
    private void ExpireHeldFrame()
    {
        if (heldFrameSince > 0 && Environment.TickCount64 - heldFrameSince > 3000) { switchStartedAt = 0; ReleaseHeldFrame(); }
    }
}
