using System.Buffers.Binary;
using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
using System.Threading.Channels;
using BlackPearl.Core;

// TURN over TLS (TurnOverTls.cs): libjuice reaches TURN servers over UDP only, so the PC bridges one TLS TURN server to a
// UDP socket on 127.0.0.1. Offline: how the room server's list is reshaped, and the bridge's framing against a stand-in
// server over plain TCP. Live (--turn-tls <server>): two peers that reach each other only through the room server's
// relay, one of them only over TLS.
static class TurnOverTlsFixture
{
    const string User = "us%3Aer", Pass = "p%40ss";
    static readonly string[] Served =
    [
        "stun:stun.example.net:3478",
        "stun:stun.example.net:443",
        $"turn://{User}:{Pass}@turn.example.net:3478?transport=udp",
        $"turn://{User}:{Pass}@turn.example.net:3478?transport=tcp",
        $"turns://{User}:{Pass}@turn.example.net:5349?transport=tcp",
        $"turn://{User}:{Pass}@turn.example.net:443?transport=udp",
        $"turn://{User}:{Pass}@turn.example.net:80?transport=tcp",
        $"turns://{User}:{Pass}@turn.example.net:443?transport=tcp",
    ];

    public static async Task Run(Action<bool, string> check)
    {
        string? bridged = null;
        int? Port(string host, int port, bool tls) { bridged = $"{host}:{port}{(tls ? " tls" : "")}"; return 50000; }
        var routed = TurnOverTls.Route(Served, "", Port);
        check(bridged == "turn.example.net:443 tls", $"the bridge carries TURN over TLS on port 443 ({bridged})");
        check(routed.SequenceEqual([Served[0], Served[1], Served[5], $"turn://{User}:{Pass}@127.0.0.1:50000?transport=udp"]),
            "libjuice gets the STUN servers, the UDP TURN server on 443 and the bridge: two TURN servers, its limit, so both are used");
        check(TurnOverTls.Route([Served[0], Served[2], Served[7]], "", Port)[1] == Served[2], "without one on 443, the first UDP TURN server is kept");
        check(TurnOverTls.Route(Served, "only", Port).SequenceEqual([Served[0], Served[1], $"turn://{User}:{Pass}@127.0.0.1:50000?transport=udp"]),
            "BLACKPEARL_TURN_TLS=only leaves the bridge as the only relay");
        check(TurnOverTls.Route(Served, "off", Port) == Served, "BLACKPEARL_TURN_TLS=off leaves the list as the server gave it");
        check(TurnOverTls.Route(Served, "", (_, _, _) => null) == Served, "a bridge that can't start leaves the list as it was");
        string[] stunOnly = ["stun:stun.example.net:3478"];
        check(TurnOverTls.Route(stunOnly, "", Port) == stunOnly, "a list without TURN over TCP or TLS is left as it was");
        check(TurnOverTls.Route(routed, "", Port).SequenceEqual(routed), "a list already routed isn't routed again");
        bridged = null;
        TurnOverTls.Route([Served[0], Served[2], Served[3]], "", Port);
        check(bridged == "turn.example.net:3478", "without TLS, TURN over TCP is bridged, over plain TCP");
        bridged = null;
        TurnOverTls.Route([Served[0], "turns:turn.example.net:443?transport=tcp"], "", Port);
        check(bridged is null, "a TURN server without credentials isn't bridged");

        check(IcePeer.HostPort("a=candidate:1 1 UDP 123 192.0.2.1 51234 typ host") == 51234 &&
            IcePeer.HostPort("candidate:2 1 udp 123 2001:db8::1 51234 typ host generation 0") == 51234,
            "the peer's UDP port comes from a local host candidate, regardless of address family");
        check(new[] { "UDP 123 192.0.2.1 51234 typ relay", "UDP 123 192.0.2.1 51234 typ srflx", "TCP 123 192.0.2.1 51234 typ host",
            "UDP 123 192.0.2.1 0 typ host", "UDP 123 192.0.2.1 65536 typ host", "UDP" }
            .All(fields => IcePeer.HostPort("candidate:1 1 " + fields) is null), "only well-formed UDP host ports can wake the peer");
        if (OperatingSystem.IsWindows()) await Gathering(check);
        await Framing(check);
    }

    // Give the native peer a local TURN endpoint, with no other peer to send it packets. On a PC where the
    // Windows IPv6 loopback wake-up is lost the first Allocate otherwise takes a minute, past the phone's timeout.
    static async Task Gathering(Action<bool, string> check)
    {
        using var server = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
        var port = ((IPEndPoint)server.Client.LocalEndPoint!).Port;
        using var stun = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
        using var peer = new PeerTransport([$"turn://test:example@127.0.0.1:{port}?transport=udp", $"stun:localhost:{((IPEndPoint)stun.Client.LocalEndPoint!).Port}"]);
        var timer = Stopwatch.StartNew();
        peer.StartOffer();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(5));
        var packet = await server.ReceiveAsync(timeout.Token);
        check(packet.Buffer.Length >= 20 && BinaryPrimitives.ReadUInt16BigEndian(packet.Buffer) == 3,
            $"a Windows peer requests a relay before the phone times out, without incoming traffic ({timer.ElapsedMilliseconds} ms)");
    }

    // A stand-in TURN server on plain TCP that records each frame it reads and answers with the frames it is told to.
    sealed class StandIn : IDisposable
    {
        readonly TcpListener listener = new(IPAddress.Loopback, 0);
        public readonly Channel<(int Connection, byte[] Frame)> Frames = Channel.CreateUnbounded<(int, byte[])>();
        public readonly List<NetworkStream> Connections = [];
        public int Port => ((IPEndPoint)listener.LocalEndpoint).Port;
        public StandIn() { listener.Start(); _ = Accept(); }
        async Task Accept()
        {
            try
            {
                while (true)
                {
                    var client = await listener.AcceptTcpClientAsync();
                    var stream = client.GetStream(); int number;
                    lock (Connections) { Connections.Add(stream); number = Connections.Count; }
                    _ = Read(stream, number);
                }
            }
            catch (ObjectDisposedException) { } catch (SocketException) { }
        }
        async Task Read(NetworkStream stream, int number)
        {
            var header = new byte[4];
            try
            {
                while (true)
                {
                    await stream.ReadExactlyAsync(header);
                    var length = BinaryPrimitives.ReadUInt16BigEndian(header.AsSpan(2));
                    var total = header[0] >> 6 == 0 ? 20 + length : (4 + length + 3) & ~3;
                    var frame = new byte[total]; header.CopyTo(frame, 0);
                    await stream.ReadExactlyAsync(frame.AsMemory(4));
                    Frames.Writer.TryWrite((number, frame));
                }
            }
            catch (Exception) { }
        }
        public void Dispose() { listener.Stop(); lock (Connections) foreach (var c in Connections) c.Dispose(); }
    }

    static byte[] Stun(ushort type, byte id, int attributes = 0)
    {
        var message = new byte[20 + attributes];
        BinaryPrimitives.WriteUInt16BigEndian(message, type);
        BinaryPrimitives.WriteUInt16BigEndian(message.AsSpan(2), (ushort)attributes);
        BinaryPrimitives.WriteUInt32BigEndian(message.AsSpan(4), 0x2112A442);
        message.AsSpan(8, 12).Fill(id);
        return message;
    }

    static byte[] ChannelData(int length)
    {
        var message = new byte[4 + length];
        BinaryPrimitives.WriteUInt16BigEndian(message, 0x4000);
        BinaryPrimitives.WriteUInt16BigEndian(message.AsSpan(2), (ushort)length);
        for (var i = 0; i < length; i++) message[4 + i] = (byte)(i + 1);
        return message;
    }

    static async Task Framing(Action<bool, string> check)
    {
        using var standIn = new StandIn();
        var connects = 0;
        var bridge = TurnBridge.Start("turn.example.net", 443, true, async (_, _, token) =>
        {
            Interlocked.Increment(ref connects);
            var client = new TcpClient(); await client.ConnectAsync(IPAddress.Loopback, standIn.Port, token);
            return client.GetStream();
        });
        var to = new IPEndPoint(IPAddress.Loopback, bridge.LocalPort);
        using var first = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
        using var second = new UdpClient(new IPEndPoint(IPAddress.Loopback, 0));
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(20));
        async Task<(int Connection, byte[] Frame)> Next() => await standIn.Frames.Reader.ReadAsync(timeout.Token);

        var allocate = Stun(0x0003, 1);
        await first.SendAsync(allocate, to); await first.SendAsync(allocate, to);
        // The server asks for credentials; a copy of the first Allocate that crosses the 401 gets nothing more, since
        // libjuice would take a second 401 for a failed sign-in.
        var first401 = await Next();
        NetworkStream asked; lock (standIn.Connections) asked = standIn.Connections[0];
        var unauthorized = Stun(0x0113, 1, 4);
        await asked.WriteAsync(unauthorized, timeout.Token);
        var got401 = await first.ReceiveAsync(timeout.Token);
        await first.SendAsync(allocate, to);
        using (var none = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token))
        {
            none.CancelAfter(300);
            var again401 = false;
            try { await first.ReceiveAsync(none.Token); again401 = true; } catch (OperationCanceledException) { }
            check(first401.Frame.SequenceEqual(allocate) && got401.Buffer.SequenceEqual(unauthorized) && !again401,
                "a repeat of a request the server refused gets nothing, not the refusal again");
        }
        // The same Allocate again with credentials, as libjuice sends it after the server's 401, under the same id.
        var authenticated = Stun(0x0003, 1, 8);
        await first.SendAsync(authenticated, to);
        var refresh = Stun(0x0004, 2, 8);
        await first.SendAsync(refresh, to);
        var data = ChannelData(5);
        await first.SendAsync(data, to);
        var a2 = await Next(); var b = await Next(); var c = await Next();
        check(b.Frame.SequenceEqual(refresh),
            "a STUN request goes on the stream once, though libjuice sent it again while the connection was being made");
        check(a2.Frame.SequenceEqual(authenticated), "a request with new content under an id already sent goes on the stream");
        check(c.Frame.Length == 12 && c.Frame.AsSpan(0, 9).SequenceEqual(data) && c.Frame[9..].All(x => x == 0),
            "ChannelData is padded to four bytes on the stream");

        var indication = Stun(0x0016, 3);
        await first.SendAsync(indication, to); await first.SendAsync(indication, to);
        check((await Next()).Frame.SequenceEqual(indication) && (await Next()).Frame.SequenceEqual(indication), "indications are sent each time");

        await first.SendAsync(new byte[] { 0x80, 0, 0, 0, 1, 2, 3, 4 }, to);
        await first.SendAsync(Stun(0x0003, 4)[..19], to);
        await second.SendAsync(Stun(0x0003, 5), to);
        var other = await Next();
        check(other.Connection == 2 && other.Frame.SequenceEqual(Stun(0x0003, 5)),
            "another libjuice socket gets a connection of its own, and what is neither STUN nor ChannelData isn't sent");

        NetworkStream server; lock (standIn.Connections) server = standIn.Connections[0];
        var reply = ChannelData(6);
        var padded = new byte[12]; reply.CopyTo(padded, 0);
        var success = Stun(0x0103, 1, 4);
        await server.WriteAsync(padded.Concat(success).ToArray(), timeout.Token);
        var r1 = await first.ReceiveAsync(timeout.Token); var r2 = await first.ReceiveAsync(timeout.Token);
        check(r1.Buffer.SequenceEqual(reply) && r2.Buffer.SequenceEqual(success),
            "what the server sends reaches the libjuice socket that made the connection, one datagram each, without padding");
        // libjuice repeats a request whose answer it lost: the answer goes to it again, and the server isn't asked twice.
        await first.SendAsync(authenticated, to);
        var resent = await first.ReceiveAsync(timeout.Token);
        await first.SendAsync(allocate, to);
        await first.SendAsync(indication, to);
        check(resent.Buffer.SequenceEqual(success) && (await Next()).Frame.SequenceEqual(indication),
            "a request answered already gets its answer again, and an earlier one under its id that the server answered for the later one gets nothing");

        server.Dispose();
        await Task.Delay(300, timeout.Token);
        await first.SendAsync(Stun(0x0004, 6), to);
        var again = await Next();
        check(again.Connection == 3 && Volatile.Read(ref connects) == 3, "when the server closes the connection, the next message opens a new one");

        // A new libjuice socket on the port of one that closed starts with an Allocate under a new id.
        NetworkStream third; lock (standIn.Connections) third = standIn.Connections[2];
        await first.SendAsync(Stun(0x0003, 7), to);
        var replaced = await Next();
        var gone = await third.ReadAsync(new byte[1], timeout.Token);
        check(replaced.Connection == 4 && gone == 0, "an Allocate under a new id gets a new connection, and the old one is closed");

        // A plain TCP bridge, for a server without TURN over TLS, makes no TLS handshake.
        var plain = TurnBridge.Start("127.0.0.1", standIn.Port, false);
        await first.SendAsync(Stun(0x0003, 8), new IPEndPoint(IPAddress.Loopback, plain.LocalPort));
        var direct = await Next();
        check(direct.Connection == 5 && direct.Frame.SequenceEqual(Stun(0x0003, 8)), "TURN over TCP is bridged over plain TCP");

        var (idle, check_) = (TurnBridge.Idle, TurnBridge.IdleCheck);
        TurnBridge.Idle = TimeSpan.FromMilliseconds(400); TurnBridge.IdleCheck = TimeSpan.FromMilliseconds(100);
        try
        {
            await second.SendAsync(Stun(0x0004, 9), new IPEndPoint(IPAddress.Loopback, plain.LocalPort));
            var quiet = await Next();
            NetworkStream idler; lock (standIn.Connections) idler = standIn.Connections[quiet.Connection - 1];
            var clock = Stopwatch.StartNew();
            var closed = await idler.ReadAsync(new byte[1], timeout.Token);
            check(closed == 0 && clock.ElapsedMilliseconds < 3000, $"a connection with nothing on it closes once idle ({clock.ElapsedMilliseconds} ms)");
        }
        finally { (TurnBridge.Idle, TurnBridge.IdleCheck) = (idle, check_); }

        var tries = 0;
        var counting = TurnBridge.Start("turn.example.net", 443, true, (_, _, _) => { Interlocked.Increment(ref tries); return Task.FromException<Stream>(new SocketException((int)SocketError.ConnectionRefused)); });
        var counted = new IPEndPoint(IPAddress.Loopback, counting.LocalPort);
        for (var i = 0; i < 5; i++) { await first.SendAsync(Stun(0x0003, (byte)(10 + i)), counted); await second.SendAsync(Stun(0x0003, (byte)(20 + i)), counted); await Task.Delay(100, timeout.Token); }
        check(tries <= 2, $"after a failed connection the bridge waits before dialling again: {tries} tries for 10 requests from two sockets");
    }

    // Through the live room server's relay: the PC's side has only the bridge, the phone's side only UDP TURN, both relay
    // only, as when a VPN on the PC lets no UDP out.
    public static async Task Live(string server, Action<bool, string> check)
    {
        using var timeout = new CancellationTokenSource(TimeSpan.FromMinutes(2));
        using var socket = new System.Net.WebSockets.ClientWebSocket();
        await socket.ConnectAsync(new Uri(new Uri(server.Replace("https://", "wss://").Replace("http://", "ws://")), "/room"), timeout.Token);
        await SocketMessages.SendAsync(socket, new("enter", Text: "TURN over TLS", Data: Wire.Serialize(new EnterRequest(RoomProtocol.Version, Temporary: true))), timeout.Token);
        var ice = Wire.Read<Welcome>((await SocketMessages.ReadAsync(socket, timeout.Token))!.Data!).IceServers;
        check(ice.Any(s => s.StartsWith("turns:")), "the room server hands out TURN over TLS");
        var tlsOnly = TurnOverTls.Route(ice, "only", (host, port, tls) => TurnBridge.Start(host, port, tls).LocalPort);
        var udpOnly = TurnOverTls.Route(ice, "off", (_, _, _) => null).Where(s => !s.StartsWith("turn") || s.Contains("transport=udp")).ToArray();
        foreach (var (name, pc, phone) in new[] { ("PC over TLS, phone over UDP", tlsOnly, udpOnly), ("both over TLS", tlsOnly, tlsOnly) })
        {
            var clock = Stopwatch.StartNew();
            using var host = new PeerTransport(pc, true);
            using var guest = new PeerTransport(phone, true) { AnnounceLanes = false };
            var routes = new List<string>();
            host.Status += s => { lock (routes) routes.Add(s); };
            var signals = Channel.CreateUnbounded<(PeerTransport Peer, string Type, string Data)>();
            host.Signal += (type, data) => signals.Writer.TryWrite((guest, type, data));
            guest.Signal += (type, data) => signals.Writer.TryWrite((host, type, data));
            using var pumping = CancellationTokenSource.CreateLinkedTokenSource(timeout.Token);
            var pump = Task.Run(async () => { await foreach (var s in signals.Reader.ReadAllAsync(pumping.Token)) s.Peer.ReceiveSignal(s.Type, s.Data); });
            var source = new RelayStreamingFixture.GeneratedSource(); host.ResolveMedia = id => id == source.Media.Id ? source : null;
            host.StartOffer();
            await Task.WhenAll(host.Ready, guest.Ready, host.ControlReady, guest.ControlReady).WaitAsync(TimeSpan.FromSeconds(40), timeout.Token);
            var connected = clock.ElapsedMilliseconds;
            check(routes.Contains("Connected through relay"), $"{name}: connected through the relay in {connected} ms");
            var bytes = Math.Min(source.Media.Length, 8L * 1024 * 1024);
            var timer = Stopwatch.StartNew();
            var readers = Enumerable.Range(0, MediaStreaming.Window).Select(async reader =>
            {
                for (var offset = (long)reader * MediaStreaming.ChunkBytes; offset < bytes; offset += MediaStreaming.Window * MediaStreaming.ChunkBytes)
                {
                    var count = (int)Math.Min(MediaStreaming.ChunkBytes, bytes - offset);
                    var read = await guest.ReadAsync(source.Media.Id, offset, count, timeout.Token);
                    if (!read.SequenceEqual(RelayStreamingFixture.GeneratedSource.Bytes(offset, count))) throw new IOException("Corrupted range");
                }
            });
            await Task.WhenAll(readers);
            Console.WriteLine($"{name}: {bytes * 8 / timer.Elapsed.TotalSeconds / 1000000:F2} Mbps");
            pumping.Cancel(); try { await pump; } catch (OperationCanceledException) { }
        }
    }
}
