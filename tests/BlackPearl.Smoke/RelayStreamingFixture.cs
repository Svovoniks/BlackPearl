using System.Diagnostics;
using System.Threading.Channels;
using BlackPearl.Core;

static class RelayStreamingFixture
{
    public static async Task Run(string server, Action<bool, string> check)
    {
        using var timeout = new CancellationTokenSource(TimeSpan.FromMinutes(3));
        using var socket = new System.Net.WebSockets.ClientWebSocket();
        await socket.ConnectAsync(new Uri(new Uri(server.Replace("https://", "wss://").Replace("http://", "ws://")), "/room"), timeout.Token);
        await SocketMessages.SendAsync(socket, new("enter", Text: "Transport regression", Data: Wire.Serialize(new EnterRequest(RoomProtocol.Version, Temporary: true))), timeout.Token);
        try
        {
            var identity = Wire.Read<Welcome>((await SocketMessages.ReadAsync(socket, timeout.Token))!.Data!);
            check(identity.IceServers.Any(s => s.StartsWith("turn:")), "live service provides relay credentials");
            using var host = new PeerTransport(identity.IceServers, true);
            using var guest = new PeerTransport(identity.IceServers, true);
            var signals = Channel.CreateUnbounded<(PeerTransport Peer, string Type, string Data)>();
            host.Signal += (type, data) => signals.Writer.TryWrite((guest, type, data));
            guest.Signal += (type, data) => signals.Writer.TryWrite((host, type, data));
            var pump = Task.Run(async () => { await foreach (var s in signals.Reader.ReadAllAsync(timeout.Token)) s.Peer.ReceiveSignal(s.Type, s.Data); });
            var source = new GeneratedSource(); host.ResolveMedia = id => id == source.Media.Id ? source : null;
            host.StartOffer();
            await Task.WhenAll(host.Ready, guest.Ready, host.ControlReady, guest.ControlReady).WaitAsync(TimeSpan.FromSeconds(35), timeout.Token);
            // Through the relay the member who offered opens the extra media connections.
            var waited = Stopwatch.StartNew();
            while (guest.OpenMediaLanes < PeerTransport.MediaLanes && waited.Elapsed < TimeSpan.FromSeconds(30)) await Task.Delay(100, timeout.Token);
            check(host.OpenMediaLanes == PeerTransport.MediaLanes && guest.OpenMediaLanes == PeerTransport.MediaLanes,
                $"a relayed room opens {PeerTransport.MediaLanes} extra media connections ({host.OpenMediaLanes} and {guest.OpenMediaLanes} after {waited.ElapsedMilliseconds} ms)");
            var received = new System.Collections.Concurrent.ConcurrentDictionary<long, TaskCompletionSource>();
            guest.ControlMessage += message => { if (received.TryGetValue(message.Number, out var done)) done.TrySetResult(); };
            var slowest = 0L;
            var controls = Task.Run(async () => {
                for (var index = 1; index <= 15; index++) {
                    var done = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously); received[index] = done;
                    var clock = Stopwatch.StartNew(); host.SendControl(new("notice", Number: index));
                    await done.Task.WaitAsync(TimeSpan.FromSeconds(30), timeout.Token);
                    slowest = Math.Max(slowest, clock.ElapsedMilliseconds); await Task.Delay(200, timeout.Token);
                }
            });
            var timer = Stopwatch.StartNew();
            // Continuous movie-sized traffic, with concurrent playback commands.
            var readers = Enumerable.Range(0, MediaStreaming.Window).Select(async reader => {
                for (var offset = (long)reader * MediaStreaming.ChunkBytes; offset < source.Media.Length; offset += MediaStreaming.Window * MediaStreaming.ChunkBytes) {
                    var count = (int)Math.Min(MediaStreaming.ChunkBytes, source.Media.Length - offset);
                    var bytes = await guest.ReadAsync(source.Media.Id, offset, count, timeout.Token);
                    if (bytes.Length != count || !bytes.SequenceEqual(GeneratedSource.Bytes(offset, count))) throw new IOException("Corrupted relay range");
                }
            });
            await Task.WhenAll(readers); await controls;
            check(host.UsesIsolatedMedia && guest.UsesIsolatedMedia, "media uses an independent connection on both peers");
            check(guest.LaneReads > source.Media.Length / MediaStreaming.ChunkBytes / 2, $"most reads went over the extra connections ({guest.LaneReads})");
            Console.WriteLine($"Relay transfer: {source.Media.Length * 8 / timer.Elapsed.TotalSeconds / 1000000:F2} Mbps over {1 + guest.OpenMediaLanes} connections; slowest control {slowest} ms");
            Console.WriteLine($"Relay transfer on one connection, as with an older version: {await OneConnection(identity.IceServers, source, timeout.Token):F2} Mbps");
            check(slowest < 3000, "playback controls remain responsive during continuous relay transfer");
            await StreamingAudioFixture.Run(Path.Combine("artifacts/relay-audio", Guid.NewGuid().ToString("N")), check, iceServers: identity.IceServers, relayOnly: true);
            timeout.Cancel(); try { await pump; } catch (OperationCanceledException) { }
        }
        finally
        {
            socket.Abort();
        }
    }
    // The same transfer with a member that never announces lanes, for comparison on today's network.
    private static async Task<double> OneConnection(string[] iceServers, GeneratedSource source, CancellationToken ct)
    {
        using var host = new PeerTransport(iceServers, true);
        using var guest = new PeerTransport(iceServers, true) { AnnounceLanes = false };
        var signals = Channel.CreateUnbounded<(PeerTransport Peer, string Type, string Data)>();
        host.Signal += (type, data) => signals.Writer.TryWrite((guest, type, data));
        guest.Signal += (type, data) => signals.Writer.TryWrite((host, type, data));
        using var stop = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var pump = Task.Run(async () => { try { await foreach (var s in signals.Reader.ReadAllAsync(stop.Token)) s.Peer.ReceiveSignal(s.Type, s.Data); } catch (OperationCanceledException) { } });
        host.ResolveMedia = id => id == source.Media.Id ? source : null;
        host.StartOffer();
        await Task.WhenAll(host.Ready, guest.Ready).WaitAsync(TimeSpan.FromSeconds(35), ct);
        var timer = Stopwatch.StartNew();
        await Task.WhenAll(Enumerable.Range(0, MediaStreaming.Window).Select(async reader => {
            for (var offset = (long)reader * MediaStreaming.ChunkBytes; offset < source.Media.Length; offset += MediaStreaming.Window * MediaStreaming.ChunkBytes)
                await guest.ReadAsync(source.Media.Id, offset, (int)Math.Min(MediaStreaming.ChunkBytes, source.Media.Length - offset), ct);
        }));
        var mbps = source.Media.Length * 8 / timer.Elapsed.TotalSeconds / 1000000;
        stop.Cancel(); await pump;
        return mbps;
    }
    internal sealed class GeneratedSource : IMediaSource
    {
        public SharedMedia Media { get; } = new("relay-test", "Generated bytes", 12 * 1024 * 1024, ".bin");
        public static byte[] Bytes(long offset, int count) => Enumerable.Range(0, count).Select(i => (byte)((offset + i) * 31 + (offset + i) / 251)).ToArray();
        public Task<byte[]> ReadAsync(long offset, int count, CancellationToken ct) => Task.FromResult(Bytes(offset, count));
    }
}
