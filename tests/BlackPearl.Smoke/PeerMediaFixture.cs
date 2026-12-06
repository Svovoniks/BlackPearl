using System.Buffers.Binary;
using System.Reflection;
using System.Threading.Channels;
using DataChannelDotnet;
using DataChannelDotnet.Data;
using DataChannelDotnet.Impl;
using BlackPearl.Core;

static class PeerMediaFixture
{
    public static async Task Run(Action<bool, string> check)
    {
        // A minimal pre-upgrade peer validates both directions of compatibility.
        foreach (var newHost in new[] { true, false })
        {
            using var modern = new PeerTransport([]);
            using var legacy = new RtcPeerConnection(new RtcPeerConfiguration { MaxMessageSize = 65536 });
            using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(15));
            var signals = Channel.CreateUnbounded<Action>();
            modern.Signal += (type, data) => signals.Writer.TryWrite(() => {
                if (type == "sdp") legacy.SetRemoteDescription(Wire.Read<RtcDescription>(data));
                else legacy.AddRemoteCandidate(Wire.Read<RtcCandidate>(data));
            });
            legacy.OnLocalDescriptionSafe += (_, description) => signals.Writer.TryWrite(() => modern.ReceiveSignal("sdp", Wire.Serialize(description)));
            legacy.OnCandidateSafe += (_, candidate) => signals.Writer.TryWrite(() => modern.ReceiveSignal("ice", Wire.Serialize(candidate)));
            var pump = Task.Run(async () => { try { await foreach (var action in signals.Reader.ReadAllAsync(cancellation.Token)) action(); } catch (OperationCanceledException) { } });
            IRtcDataChannel? mediaChannel = null;
            var mediaOpen = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            var reply = new TaskCompletionSource<byte[]>(TaskCreationOptions.RunContinuationsAsynchronously);
            var source = new BytesSource(); modern.ResolveMedia = id => id == source.Media.Id ? source : null;
            void Attach(IRtcDataChannel channel)
            {
                if (channel.Label != "media") return;
                mediaChannel = channel;
                channel.OnOpen += _ => mediaOpen.TrySetResult(); if (channel.IsOpen) mediaOpen.TrySetResult();
                channel.OnTextReceivedSafe += (_, text) => {
                    var message = Wire.Read<WireMessage>(text.Text);
                    if (message.Type == "bytes") reply.TrySetResult(Wire.Read<Reply>(message.Data!).Bytes);
                    if (message.Type != "read") return;
                    var request = Wire.Read<Request>(message.Data!);
                    // Old hosts return JSON even when the guest offers binary.
                    channel.Send(Wire.Serialize(new WireMessage("bytes", Data: Wire.Serialize(new Reply(request.Id, source.Bytes(request.Offset, request.Count))))));
                };
            }
            legacy.OnDataChannel += (_, channel) => Attach(channel);
            if (newHost) modern.StartOffer();
            else { legacy.CreateDataChannel(new RtcCreateDataChannelArgs { Label = "watchroom-control-v2" }); Attach(legacy.CreateDataChannel(new RtcCreateDataChannelArgs { Label = "media" })); }
            await Task.WhenAll(modern.Ready, mediaOpen.Task).WaitAsync(cancellation.Token);
            byte[] bytes;
            if (newHost) {
                mediaChannel!.Send(Wire.Serialize(new WireMessage("read", Data: Wire.Serialize(new Request(Guid.NewGuid().ToString("N"), source.Media.Id, 123, 32768)))));
                bytes = await reply.Task.WaitAsync(cancellation.Token);
            } else bytes = await modern.ReadAsync(source.Media.Id, 123, 32768, cancellation.Token);
            check(bytes.SequenceEqual(source.Bytes(123, 32768)), newHost ? "new host preserves legacy JSON media replies" : "new guest accepts legacy JSON media replies");
            check(!modern.UsesIsolatedMedia, "legacy peers do not require the optional isolated connection");
            cancellation.Cancel(); await pump;
        }
        await SendWhileDisposed(check);
        await FileBesideConversion(check);
        await MediaLanes(check, announced: true);
        await MediaLanes(check, announced: false);
    }
    // Where the media route leaves the local network, reads are spread over a few more connections, as one connection's
    // speed falls with the round trip and lost packets. A lane that closes takes no read with it, and is replaced. A
    // member on an older version never announces lanes and keeps the one media connection.
    private static async Task MediaLanes(Action<bool, string> check, bool announced)
    {
        using var host = new PeerTransport([]) { LanesOnLocalRoutes = true };
        using var guest = new PeerTransport([]) { AnnounceLanes = announced };
        using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        var signals = Channel.CreateUnbounded<Action>();
        host.Signal += (type, data) => signals.Writer.TryWrite(() => guest.ReceiveSignal(type, data));
        guest.Signal += (type, data) => signals.Writer.TryWrite(() => host.ReceiveSignal(type, data));
        var pump = Task.Run(async () => { try { await foreach (var action in signals.Reader.ReadAllAsync(cancellation.Token)) action(); } catch (OperationCanceledException) { } });
        var file = new BytesSource(); var guestFile = new BytesSource();
        host.ResolveMedia = id => id == file.Media.Id ? file : null;
        guest.ResolveMedia = id => id == guestFile.Media.Id ? guestFile : null;
        host.StartOffer();
        await Task.WhenAll(host.Ready, guest.Ready).WaitAsync(cancellation.Token);
        async Task<bool> ReadAll(PeerTransport reader, int rounds)
        {
            var ok = true;
            for (var round = 0; round < rounds; round++)
            {
                var reads = Enumerable.Range(0, 16).Select(i => (Offset: (long)(i * 4001 % 32768), Task: reader.ReadAsync(file.Media.Id, i * 4001 % 32768, 32768, cancellation.Token))).ToArray();
                foreach (var (offset, task) in reads) ok &= (await task).SequenceEqual(file.Bytes(offset, 32768));
            }
            return ok;
        }
        if (!announced)
        {
            await Task.Delay(2000);
            check(await ReadAll(guest, 4) && host.OpenMediaLanes == 0 && guest.OpenMediaLanes == 0 && guest.LaneReads == 0,
                "a member that does not announce lanes keeps reading on the one media connection");
            cancellation.Cancel(); await pump; return;
        }
        var waited = System.Diagnostics.Stopwatch.StartNew();
        while ((host.OpenMediaLanes < PeerTransport.MediaLanes || guest.OpenMediaLanes < PeerTransport.MediaLanes) && waited.Elapsed < TimeSpan.FromSeconds(20)) await Task.Delay(100);
        check(host.OpenMediaLanes == PeerTransport.MediaLanes && guest.OpenMediaLanes == PeerTransport.MediaLanes,
            $"both members open {PeerTransport.MediaLanes} extra media connections ({host.OpenMediaLanes} and {guest.OpenMediaLanes})");
        check(await ReadAll(guest, 6) && guest.LaneReads >= 48, $"a viewer's reads are spread over the extra connections ({guest.LaneReads} of 96 on them)");
        // Reads go both ways: whoever answered reads from the other on the same lanes.
        var back = await Task.WhenAll(Enumerable.Range(0, 8).Select(i => host.ReadAsync(guestFile.Media.Id, i * 1024, 32768, cancellation.Token)));
        check(back.Select((bytes, i) => bytes.SequenceEqual(guestFile.Bytes(i * 1024, 32768))).All(same => same) && host.LaneReads > 0,
            $"the member who offered reads from the other over the same connections ({host.LaneReads} of 8 on them)");
        // One lane closes with reads on it, held at the host until it has: they go out again on another connection.
        var gate = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        var held = new GatedSource(file, gate.Task);
        host.ResolveMedia = id => id == held.Media.Id ? held : null;
        var reading = ReadAll(guest, 1);
        waited.Restart();
        PeerTransport.MediaLane? busy = null;
        while ((busy = guest.Lanes.FirstOrDefault(lane => Volatile.Read(ref lane.Active) > 0)) is null && waited.Elapsed < TimeSpan.FromSeconds(5)) await Task.Delay(10);
        var dropped = host.Lanes.First(lane => lane.Number == busy!.Number);
        host.CloseLane(dropped, "check");
        waited.Restart();
        while (guest.LaneRetries == 0 && waited.Elapsed < TimeSpan.FromSeconds(10)) await Task.Delay(10);
        gate.TrySetResult();
        check(await reading && guest.LaneRetries > 0, $"reads on a lane that closes are answered over another connection ({guest.LaneRetries} sent again)");
        host.ResolveMedia = id => id == file.Media.Id ? file : null;
        waited.Restart();
        while ((host.OpenMediaLanes < PeerTransport.MediaLanes || host.Lanes.Any(lane => lane.Number == dropped.Number)) && waited.Elapsed < TimeSpan.FromSeconds(20)) await Task.Delay(100);
        check(host.OpenMediaLanes == PeerTransport.MediaLanes && host.Lanes.All(lane => lane.Number != dropped.Number),
            $"a lane that closed is replaced by a new one ({host.OpenMediaLanes} open)");
        cancellation.Cancel(); await pump;
    }
    // A viewer changing to a lower quality fetches the converted stream's pieces while the file plays on. A piece that is
    // still converting is answered only after the converter's few seconds, then asked for again. The host answered its
    // reads strictly in the order they came, so the file's reads waited behind each of those: on 2026-11-29 a viewer's file
    // fell from 9-15 Mbit/s to about 1 Mbit/s the moment the switch began, and the room stalled for 85 seconds. Here the
    // viewer reads the file in order, as the player does, while asking again and again for a piece that never converts.
    private static async Task FileBesideConversion(Action<bool, string> check)
    {
        using var host = new PeerTransport([]); using var guest = new PeerTransport([]);
        using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(60));
        var signals = Channel.CreateUnbounded<Action>();
        host.Signal += (type, data) => signals.Writer.TryWrite(() => guest.ReceiveSignal(type, data));
        guest.Signal += (type, data) => signals.Writer.TryWrite(() => host.ReceiveSignal(type, data));
        var pump = Task.Run(async () => { try { await foreach (var action in signals.Reader.ReadAllAsync(cancellation.Token)) action(); } catch (OperationCanceledException) { } });
        var file = new BytesSource(); var converting = new Converting();
        host.ResolveMedia = id => id == file.Media.Id ? file : id == converting.Media.Id ? converting : null;
        host.StartOffer();
        await Task.WhenAll(host.Ready, guest.Ready).WaitAsync(cancellation.Token);

        async Task<(long Bytes, long SlowestMs)> ReadFile(TimeSpan length)
        {
            var clock = System.Diagnostics.Stopwatch.StartNew(); long bytes = 0, slowest = 0;
            while (clock.Elapsed < length)
            {
                var began = clock.ElapsedMilliseconds;
                // Four reads at a time, as the player's input keeps a few on their way.
                var reads = Enumerable.Range(0, 4).Select(i => guest.ReadAsync(file.Media.Id, i % 2 * 32768, 32768, cancellation.Token)).ToArray();
                await Task.WhenAll(reads);
                bytes += reads.Length * 32768; slowest = Math.Max(slowest, clock.ElapsedMilliseconds - began);
            }
            return (bytes, slowest);
        }
        var alone = await ReadFile(TimeSpan.FromSeconds(4));
        using var asking = CancellationTokenSource.CreateLinkedTokenSource(cancellation.Token);
        var piece = Task.Run(async () =>
        {
            while (!asking.IsCancellationRequested)
                try { await guest.ReadAsync(converting.Media.Id, 0, 8, asking.Token); }
                catch (PeerBusyException) { await Task.Delay(100, asking.Token); }
        });
        await Task.Delay(300);
        var beside = await ReadFile(TimeSpan.FromSeconds(12));
        asking.Cancel();
        try { await piece; } catch (OperationCanceledException) { }
        Console.WriteLine($"File reads: {alone.Bytes * 8 / 4 / 1000} kbit/s alone (slowest {alone.SlowestMs} ms), {beside.Bytes * 8 / 12 / 1000} kbit/s beside a piece still converting (slowest {beside.SlowestMs} ms); the piece was asked for {converting.Asked} times");
        // At least a third of the rate the file had alone, and no read waiting a converter's answer.
        check(converting.Asked >= 2 && beside.SlowestMs < 1000 && beside.Bytes / 12.0 >= alone.Bytes / 4.0 / 3,
            $"a piece still converting does not hold up the file's reads behind it ({beside.SlowestMs} ms slowest, {converting.Asked} asks)");
        cancellation.Cancel(); await pump;
    }
    // Like StreamConverter's piece: it answers after its few seconds that it is still converting.
    private sealed class Converting : IMediaSource
    {
        public int Asked;
        public SharedMedia Media { get; } = new("stream/converting/3/size", "", 8, ".ts");
        public async Task<byte[]> ReadAsync(long offset, int count, CancellationToken ct)
        {
            Interlocked.Increment(ref Asked);
            await Task.Delay(5000, ct);
            throw new PeerBusyException("That part of the stream is still being converted.");
        }
    }
    // A send can pass the open check just before another thread disposes the transport, as when the room drops a member
    // while the app is sending them library pages. The channel then throws ObjectDisposedException, which callers such as
    // the desktop's queue sharing don't expect; they handle a lost connection as IOException. The channel here is
    // disposed right after its open check, so the race is hit every time.
    private static async Task SendWhileDisposed(Action<bool, string> check)
    {
        using var offerer = new PeerTransport([]); using var answerer = new PeerTransport([]);
        using var cancellation = new CancellationTokenSource(TimeSpan.FromSeconds(15));
        var signals = Channel.CreateUnbounded<Action>();
        offerer.Signal += (type, data) => signals.Writer.TryWrite(() => answerer.ReceiveSignal(type, data));
        answerer.Signal += (type, data) => signals.Writer.TryWrite(() => offerer.ReceiveSignal(type, data));
        var pump = Task.Run(async () => { try { await foreach (var action in signals.Reader.ReadAllAsync(cancellation.Token)) action(); } catch (OperationCanceledException) { } });
        offerer.StartOffer();
        await Task.WhenAll(offerer.ControlReady, answerer.ControlReady).WaitAsync(cancellation.Token);
        var field = typeof(PeerTransport).GetField("controls", BindingFlags.NonPublic | BindingFlags.Instance)!;
        var controls = (IRtcDataChannel)field.GetValue(offerer)!;
        field.SetValue(offerer, DisposedAfterOpenCheck.Wrap(controls));
        Exception? error = null;
        try { offerer.SendControl(new("playback")); } catch (Exception ex) { error = ex; }
        check(error is IOException { InnerException: ObjectDisposedException }, $"a control send that races the transport's disposal fails as a lost connection ({error?.GetType().Name ?? "no error"})");
        field.SetValue(offerer, controls);
        cancellation.Cancel(); await pump;
    }
    // Answers the open check from the real channel, then disposes it before anything else reaches it.
    public class DisposedAfterOpenCheck : DispatchProxy
    {
        private IRtcDataChannel inner = null!;
        public static IRtcDataChannel Wrap(IRtcDataChannel inner)
        {
            var proxy = Create<IRtcDataChannel, DisposedAfterOpenCheck>();
            ((DisposedAfterOpenCheck)(object)proxy).inner = inner;
            return proxy;
        }
        protected override object? Invoke(MethodInfo? method, object?[]? args)
        {
            object? result;
            try { result = method!.Invoke(inner, args); }
            catch (TargetInvocationException ex) { System.Runtime.ExceptionServices.ExceptionDispatchInfo.Throw(ex.InnerException!); throw; }
            if (method.Name == "get_IsOpen") inner.Dispose();
            return result;
        }
    }
    private record Request(string Id, string Media, long Offset, int Count);
    private record Reply(string Id, byte[] Bytes);
    // Answers once the gate opens.
    private sealed class GatedSource(BytesSource inner, Task gate) : IMediaSource
    {
        public SharedMedia Media => inner.Media;
        public async Task<byte[]> ReadAsync(long offset, int count, CancellationToken ct) { await gate.WaitAsync(ct); return inner.Bytes(offset, count); }
    }
    private sealed class BytesSource : IMediaSource
    {
        public SharedMedia Media { get; } = new("compatibility", "Generated bytes", 65536, ".bin");
        public byte[] Bytes(long offset, int count) => Enumerable.Range(0, count).Select(i => (byte)((offset + i) % 251)).ToArray();
        public Task<byte[]> ReadAsync(long offset, int count, CancellationToken ct) => Task.FromResult(Bytes(offset, count));
    }
}
