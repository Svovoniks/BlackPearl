using System.Buffers.Binary;
using System.Collections.Concurrent;
using System.Diagnostics;
using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Threading.Channels;

namespace BlackPearl.Core;

// A relay that still works where UDP doesn't get out. libdatachannel here gathers through libjuice, which reaches TURN
// servers over UDP only: it skips `turn:…?transport=tcp` and `turns:` URLs ("TURN transports TCP and TLS are not
// supported with libjuice"). Behind a VPN or proxy that carries only TCP, the PC then learns neither its public address
// nor a relay, and nothing from away from home reaches it. So one of the room server's TURN-over-TLS URLs (or, without
// one, TURN over TCP) is bridged: libjuice speaks TURN over UDP to a socket on 127.0.0.1, and each of its sockets gets a
// connection of its own to the TURN server (TURN allocates per connection), carrying the same messages as RFC 8656
// frames them on a stream. The credentials stay in the URL libjuice is given; the bridge never reads them.
//
// libjuice takes at most two UDP TURN servers, chosen at random from the list, so the list it gets has exactly two: one
// UDP server from the room server's list (the one on port 443 when there is one, which more networks let through), and
// the bridge. With UDP working, the UDP relay serves as before; either relay is only used when no direct route exists.
public static class TurnOverTls
{
    // BLACKPEARL_TURN_TLS: `off` leaves the server's list as it is; `only` gives libjuice the bridged relay alone, to try
    // the TLS path on a network where UDP works.
    internal static string Mode => Environment.GetEnvironmentVariable("BLACKPEARL_TURN_TLS")?.Trim().ToLowerInvariant() ?? "";

    private static readonly ConcurrentDictionary<(string Host, int Port, bool Tls), Lazy<TurnBridge?>> bridges = new();

    // The room server's ICE servers as libjuice should get them.
    public static string[] Route(string[] servers) => Route(servers, Mode, BridgePort);

    internal static string[] Route(string[] servers, string mode, Func<string, int, bool, int?> bridgePort)
    {
        if (mode == "off") return servers;
        var kept = new List<string>();
        (string Server, int Port)? udp = null;
        (TurnUrl Url, int Rank)? stream = null;
        foreach (var server in servers)
        {
            if (!TurnUrl.TryParse(server, out var url)) { kept.Add(server); continue; }
            if (!url.Stream)
            {
                if (udp is null || udp.Value.Port != 443 && url.Port == 443) udp = (server, url.Port);
                continue;
            }
            // TLS on 443 looks like any HTTPS connection, which nearly every network and VPN lets through.
            var rank = (url.Tls ? 0 : 2) + (url.Port == 443 ? 0 : 1);
            if (url.UserInfo.Length > 0 && (stream is null || rank < stream.Value.Rank)) stream = (url, rank);
        }
        var port = stream is { } chosen ? bridgePort(chosen.Url.Host, chosen.Url.Port, chosen.Url.Tls) : null;
        if (port is null) return servers;
        if (udp is not null && mode != "only") kept.Add(udp.Value.Server);
        kept.Add($"turn://{stream!.Value.Url.UserInfo}@127.0.0.1:{port}?transport=udp");
        return kept.ToArray();
    }

    private static int? BridgePort(string host, int port, bool tls)
    {
        (string Host, int Port, bool Tls) key = (host.ToLowerInvariant(), port, tls);
        var starting = bridges.GetOrAdd(key, k => new(() =>
        {
            try { return TurnBridge.Start(k.Host, k.Port, k.Tls); }
            catch (Exception ex) { PlaybackDiagnostics.Failed("turn-bridge-failed", ex, new { stage = "start" }); return null; }
        }));
        var bridge = starting.Value;
        // A bridge that couldn't start is tried again for the next connection.
        if (bridge is null) bridges.TryRemove(new KeyValuePair<(string, int, bool), Lazy<TurnBridge?>>(key, starting));
        return bridge?.LocalPort;
    }

    internal readonly record struct TurnUrl(bool Tls, bool Stream, string UserInfo, string Host, int Port)
    {
        // `turn://user:pass@host:port?transport=udp`, the form the room server sends (also without the slashes).
        public static bool TryParse(string text, out TurnUrl url)
        {
            url = default;
            var colon = text.IndexOf(':');
            if (colon <= 0) return false;
            var scheme = text[..colon].ToLowerInvariant();
            if (scheme is not ("turn" or "turns")) return false;
            var rest = text[(colon + 1)..];
            if (rest.StartsWith("//", StringComparison.Ordinal)) rest = rest[2..];
            var query = "";
            var question = rest.IndexOf('?');
            if (question >= 0) { query = rest[(question + 1)..].ToLowerInvariant(); rest = rest[..question]; }
            var at = rest.LastIndexOf('@');
            var userInfo = at >= 0 ? rest[..at] : "";
            var hostPort = (at >= 0 ? rest[(at + 1)..] : rest).TrimEnd('/');
            var tls = scheme == "turns";
            var stream = tls || query.Split('&').Contains("transport=tcp");
            var portAt = hostPort.LastIndexOf(':');
            int port;
            if (portAt > 0 && !hostPort.EndsWith(']')) { if (!int.TryParse(hostPort[(portAt + 1)..], out port) || port is <= 0 or > 65535) return false; hostPort = hostPort[..portAt]; }
            else port = tls ? 5349 : 3478;
            hostPort = hostPort.Trim('[', ']');
            if (hostPort.Length == 0) return false;
            url = new(tls, stream, userInfo, hostPort, port);
            return true;
        }
    }
}

// One TURN server reached over TLS (or TCP), for any number of libjuice sockets: each gets its own connection.
internal sealed class TurnBridge
{
    // Larger than the 10 minutes an allocation lasts unrefreshed: by then the server has let go of it too.
    internal static TimeSpan Idle { get; set; } = TimeSpan.FromMinutes(11);
    // How often a connection checks whether it has been idle that long.
    internal static TimeSpan IdleCheck { get; set; } = TimeSpan.FromMinutes(1);
    private const int MaxUpstreams = 256;
    private const int Remembered = 64;
    private static readonly TimeSpan ConnectTimeout = TimeSpan.FromSeconds(10);
    // After a connection fails, new ones wait this long, so a TURN server that can't be reached isn't dialled again for
    // every retransmitted request.
    private static readonly TimeSpan RetryAfter = TimeSpan.FromSeconds(10);

    private readonly Socket socket;
    private readonly string host;
    private readonly int port;
    private readonly ConcurrentDictionary<IPEndPoint, Upstream> upstreams = new();
    private long refusedUntil;
    public int LocalPort { get; }
    // The connection to make: TLS or plain TCP to the TURN server; checks replace it with a connection to a local server.
    private readonly Func<string, int, CancellationToken, Task<Stream>> connect;

    private TurnBridge(string host, int port, Socket socket, Func<string, int, CancellationToken, Task<Stream>> connect)
    {
        this.host = host; this.port = port; this.socket = socket; this.connect = connect;
        LocalPort = ((IPEndPoint)socket.LocalEndPoint!).Port;
    }

    public static TurnBridge Start(string host, int port, bool tls, Func<string, int, CancellationToken, Task<Stream>>? connect = null)
    {
        var socket = new Socket(AddressFamily.InterNetwork, SocketType.Dgram, ProtocolType.Udp);
        try
        {
            // Without this, Windows ends the next receive with ConnectionReset after a send to a libjuice socket that has
            // closed.
            if (OperatingSystem.IsWindows()) socket.IOControl(unchecked((int)0x9800000C), [0, 0, 0, 0], null);
            socket.Bind(new IPEndPoint(IPAddress.Loopback, 0));
        }
        catch { socket.Dispose(); throw; }
        var bridge = new TurnBridge(host, port, socket, connect ?? (tls ? ConnectTls : ConnectTcp));
        _ = Task.Run(bridge.ReceiveAsync);
        return bridge;
    }

    private static async Task<Stream> ConnectTcp(string host, int port, CancellationToken token)
    {
        var client = new TcpClient(AddressFamily.InterNetwork) { NoDelay = true };
        try { await client.ConnectAsync(host, port, token); return client.GetStream(); }
        catch { client.Dispose(); throw; }
    }

    private static async Task<Stream> ConnectTls(string host, int port, CancellationToken token)
    {
        var tcp = await ConnectTcp(host, port, token);
        try
        {
            var tls = new SslStream(tcp, false);
            await tls.AuthenticateAsClientAsync(new SslClientAuthenticationOptions { TargetHost = host }, token);
            return tls;
        }
        catch { await tcp.DisposeAsync(); throw; }
    }

    private async Task ReceiveAsync()
    {
        var buffer = new byte[65536];
        EndPoint any = new IPEndPoint(IPAddress.Loopback, 0);
        while (true)
        {
            SocketReceiveFromResult received;
            try { received = await socket.ReceiveFromAsync(buffer, SocketFlags.None, any); }
            catch (SocketException) { continue; }
            catch (ObjectDisposedException) { return; }
            if (received.RemoteEndPoint is not IPEndPoint from || !IPAddress.IsLoopback(from.Address)) continue;
            if (Frame(buffer.AsSpan(0, received.ReceivedBytes)) is not { } frame) continue;
            var allocate = Allocate(frame);
            if (upstreams.TryGetValue(from, out var upstream) && allocate is { } id && !upstream.StartedBy(id))
            {
                // An Allocate under another transaction id than the one the connection was made for: a new libjuice socket
                // on the port of one that closed (libjuice doesn't release its allocation as it ends), or libjuice
                // allocating again after losing the allocation. Either way it needs a connection of its own; on the old
                // one the server would refuse it.
                upstream.Close("replaced");
                upstreams.TryRemove(new KeyValuePair<IPEndPoint, Upstream>(from, upstream));
                upstream = null;
            }
            if (upstream is null)
            {
                if (upstreams.Count >= MaxUpstreams || Environment.TickCount64 < Interlocked.Read(ref refusedUntil)) continue;
                upstream = new Upstream(this, from, allocate);
                if (!upstreams.TryAdd(from, upstream)) continue;
                _ = Task.Run(upstream.RunAsync);
            }
            upstream.Post(frame);
        }
    }

    // A datagram from libjuice as it goes on the stream, or null when it is neither a STUN message nor ChannelData.
    internal static byte[]? Frame(ReadOnlySpan<byte> datagram)
    {
        if (datagram.Length < 4) return null;
        var length = BinaryPrimitives.ReadUInt16BigEndian(datagram[2..]);
        switch (datagram[0] >> 6)
        {
            case 0:
                if (datagram.Length < 20 || datagram.Length != 20 + length) return null;
                return datagram.ToArray();
            case 1:
                if (datagram.Length < 4 + length) return null;
                // On a stream, ChannelData is padded to a multiple of four bytes.
                var frame = new byte[(4 + length + 3) & ~3];
                datagram[..(4 + length)].CopyTo(frame);
                return frame;
            default:
                return null;
        }
    }

    // The transaction id of an Allocate request, or null for anything else.
    internal static UInt128? Allocate(ReadOnlySpan<byte> frame) =>
        frame[0] >> 6 == 0 && BinaryPrimitives.ReadUInt16BigEndian(frame) == 0x0003 ? BinaryPrimitives.ReadUInt128BigEndian(frame[4..20]) : null;

    // What tells a STUN request from another: its transaction id and its content, or null for indications, responses and
    // ChannelData. libjuice resends an unanswered request byte for byte, but sends the Allocate it repeats with
    // credentials, after the server asked for them, under the same transaction id.
    internal static (UInt128 Id, int Content)? Request(ReadOnlySpan<byte> frame)
    {
        if (frame[0] >> 6 != 0) return null;
        var type = BinaryPrimitives.ReadUInt16BigEndian(frame);
        if ((type & 0x0110) != 0) return null;
        var content = new HashCode();
        content.AddBytes(frame);
        return (BinaryPrimitives.ReadUInt128BigEndian(frame[4..20]), content.ToHashCode());
    }

    // A STUN success response's transaction id, or null for anything else. Only successes are given again: libjuice
    // takes a second 401 for the Allocate it already sent again with credentials as a failed sign-in, and drops the relay.
    internal static UInt128? Success(ReadOnlySpan<byte> message) =>
        message.Length >= 20 && message[0] >> 6 == 0 && (BinaryPrimitives.ReadUInt16BigEndian(message) & 0x0110) == 0x0100
            ? BinaryPrimitives.ReadUInt128BigEndian(message[4..20]) : null;

    private sealed class Upstream(TurnBridge bridge, IPEndPoint client, UInt128? allocate)
    {
        private readonly Channel<byte[]> outgoing = Channel.CreateBounded<byte[]>(new BoundedChannelOptions(512)
            { FullMode = BoundedChannelFullMode.DropWrite, SingleReader = true });
        private readonly CancellationTokenSource lifetime = new();
        private string? closedFor;
        // libjuice retransmits requests that go unanswered, as over UDP; on a stream they must be sent once, and a second
        // Allocate would only be refused. When the server has accepted one, a repeat of it means the answer didn't reach
        // libjuice, so it is sent to libjuice again.
        private readonly HashSet<(UInt128, int)> requests = [];
        private readonly Queue<(UInt128, int)> requestOrder = new();
        // The answers, by the request they answer: the last one sent under the transaction id (the Allocate repeated with
        // credentials has the id of the one the server asked for them on).
        private readonly Dictionary<UInt128, (UInt128, int)> lastRequest = [];
        private readonly Dictionary<(UInt128, int), byte[]> responses = [];
        private long active = Environment.TickCount64;

        // Whether this connection was made for the Allocate with this transaction id.
        public bool StartedBy(UInt128 id) => allocate == id;

        public void Close(string reason)
        {
            Interlocked.CompareExchange(ref closedFor, reason, null);
            try { lifetime.Cancel(); } catch (ObjectDisposedException) { }
        }

        public void Post(byte[] frame)
        {
            if (Request(frame) is { } request)
            {
                byte[]? answered = null;
                lock (requests)
                {
                    if (!requests.Add(request)) responses.TryGetValue(request, out answered);
                    else
                    {
                        requestOrder.Enqueue(request);
                        lastRequest[request.Item1] = request;
                        if (requestOrder.Count > Remembered)
                        {
                            var forgotten = requestOrder.Dequeue();
                            requests.Remove(forgotten);
                            responses.Remove(forgotten);
                            if (lastRequest.TryGetValue(forgotten.Item1, out var last) && last == forgotten) lastRequest.Remove(forgotten.Item1);
                        }
                        answered = [];
                    }
                }
                if (answered is null) return;
                if (answered.Length > 0) { _ = Reply(answered); return; }
            }
            Volatile.Write(ref active, Environment.TickCount64);
            outgoing.Writer.TryWrite(frame);
        }

        private async Task Reply(byte[] message)
        {
            try { await bridge.socket.SendToAsync(message, SocketFlags.None, client); }
            catch (SocketException) { } catch (ObjectDisposedException) { }
        }

        public async Task RunAsync()
        {
            var clock = Stopwatch.StartNew();
            var reason = "closed";
            long sent = 0, received = 0;
            Stream? stream = null;
            using var idle = new Timer(_ =>
            {
                if (Environment.TickCount64 - Volatile.Read(ref active) >= Idle.TotalMilliseconds) Close("idle");
            }, null, IdleCheck, IdleCheck);
            try
            {
                using (var connecting = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token))
                {
                    connecting.CancelAfter(ConnectTimeout);
                    stream = await bridge.connect(bridge.host, bridge.port, connecting.Token);
                }
                PlaybackDiagnostics.Record("turn-bridge", new { state = "connected", ms = clock.ElapsedMilliseconds });
                var reading = ReadAsync(stream, n => received += n, lifetime.Token);
                var writing = WriteAsync(stream, n => sent += n, lifetime.Token);
                var done = await Task.WhenAny(reading, writing);
                try { reason = await done; }
                finally
                {
                    lifetime.Cancel();
                    try { await Task.WhenAll(reading, writing); } catch { }
                }
            }
            catch (Exception ex)
            {
                reason = Volatile.Read(ref closedFor) ?? (ex is OperationCanceledException ? "timeout" : ex.GetType().Name);
                if (stream is null)
                {
                    if (Volatile.Read(ref closedFor) is null)
                    {
                        Interlocked.Exchange(ref bridge.refusedUntil, Environment.TickCount64 + (long)RetryAfter.TotalMilliseconds);
                        PlaybackDiagnostics.Record("turn-bridge", new { state = "failed", ms = clock.ElapsedMilliseconds, error = reason });
                    }
                    reason = "";
                }
            }
            finally
            {
                Close("closed");
                bridge.upstreams.TryRemove(new KeyValuePair<IPEndPoint, Upstream>(client, this));
                outgoing.Writer.TryComplete();
                if (stream is not null)
                {
                    try { await stream.DisposeAsync(); } catch { }
                    if (reason.Length > 0) PlaybackDiagnostics.Record("turn-bridge", new { state = "closed", reason, seconds = (long)clock.Elapsed.TotalSeconds, sent, received });
                }
                lifetime.Dispose();
            }
        }

        private async Task<string> WriteAsync(Stream stream, Action<int> counted, CancellationToken token)
        {
            try
            {
                while (await outgoing.Reader.WaitToReadAsync(token))
                {
                    while (outgoing.Reader.TryRead(out var frame))
                    {
                        await stream.WriteAsync(frame, token);
                        counted(frame.Length);
                    }
                    await stream.FlushAsync(token);
                }
                return "closed";
            }
            catch (OperationCanceledException) when (Volatile.Read(ref closedFor) is { } why) { return why; }
        }

        private async Task<string> ReadAsync(Stream stream, Action<int> counted, CancellationToken token)
        {
            // The largest a STUN message can be: a 20-byte header and 65535 bytes of attributes.
            var buffer = new byte[20 + 65535];
            try
            {
                while (true)
                {
                    if (!await Fill(stream, buffer.AsMemory(0, 4), token)) return "server";
                    var length = BinaryPrimitives.ReadUInt16BigEndian(buffer.AsSpan(2));
                    int size, padded;
                    switch (buffer[0] >> 6)
                    {
                        case 0: size = padded = 20 + length; break;
                        case 1: size = 4 + length; padded = (size + 3) & ~3; break;
                        default: return "protocol";
                    }
                    if (!await Fill(stream, buffer.AsMemory(4, padded - 4), token)) return "server";
                    counted(padded);
                    Volatile.Write(ref active, Environment.TickCount64);
                    if (Success(buffer.AsSpan(0, size)) is { } id)
                        lock (requests)
                            if (lastRequest.TryGetValue(id, out var request)) responses[request] = buffer[..size];
                    try { await bridge.socket.SendToAsync(buffer.AsMemory(0, size), SocketFlags.None, client, token); }
                    catch (SocketException) { }
                }
            }
            catch (OperationCanceledException) when (Volatile.Read(ref closedFor) is { } why) { return why; }
        }

        private static async Task<bool> Fill(Stream stream, Memory<byte> into, CancellationToken token)
        {
            while (into.Length > 0)
            {
                var read = await stream.ReadAsync(into, token);
                if (read == 0) return false;
                into = into[read..];
            }
            return true;
        }
    }
}
