using System.Net;
using System.Net.Sockets;
using DataChannelDotnet.Bindings;
using DataChannelDotnet.Data;
using DataChannelDotnet.Impl;

namespace BlackPearl.Core;

internal static class IcePeer
{
    public static RtcPeerConnection Create(RtcPeerConfiguration configuration)
    {
        var peer = new RtcPeerConnection(configuration);
        if (!OperatingSystem.IsWindows()) return peer;

        // libjuice on Windows wakes its poll thread with an empty localhost datagram. Where IPv6 loopback
        // drops it, direct checks and the first TURN Allocate can wait for the idle poll timeout (60 s). The phone gives up
        // after 20 s. Wake the same poll via the peer's own UDP socket on IPv4 loopback instead.
        int started = 0, finished = 0;
        peer.OnConnectionStateChange += (_, state) =>
        {
            if (state is rtcState.RTC_CONNECTED or rtcState.RTC_CLOSED or rtcState.RTC_FAILED or rtcState.RTC_DISCONNECTED)
                Volatile.Write(ref finished, 1);
        };
        peer.OnCandidateSafe += (sender, candidate) =>
        {
            // Only a locally generated host candidate supplies the port. Never use a signaled address or port.
            if (candidate.Content.Contains(" typ relay", StringComparison.Ordinal))
                Volatile.Write(ref finished, 1);
            else if (Volatile.Read(ref started) == 0 && HostPort(candidate.Content) is { } port && Interlocked.Exchange(ref started, 1) == 0)
                _ = WakeAsync(port);
        };
        return peer;

        async Task WakeAsync(int port)
        {
            // Allow time for the server addresses to resolve. Two more chances for slow DNS, no ongoing timer.
            foreach (var delay in new[] { 250, 750, 2000 })
            {
                await Task.Delay(delay).ConfigureAwait(false);
                if (Volatile.Read(ref finished) != 0) return;
                try
                {
                    using var socket = new Socket(AddressFamily.InterNetwork, SocketType.Dgram, ProtocolType.Udp);
                    socket.SendTo(Array.Empty<byte>(), new IPEndPoint(IPAddress.Loopback, port));
                }
                catch (SocketException) { return; } // Best effort, e.g. on IPv6-only systems.
            }
        }
    }

    internal static int? HostPort(string candidate)
    {
        if (!candidate.StartsWith("a=candidate:", StringComparison.Ordinal) && !candidate.StartsWith("candidate:", StringComparison.Ordinal))
            return null;
        var fields = candidate.Split(' ', StringSplitOptions.RemoveEmptyEntries);
        return fields.Length >= 8 && fields[2].Equals("UDP", StringComparison.OrdinalIgnoreCase)
            && fields[6] == "typ" && fields[7] == "host" && ushort.TryParse(fields[5], out var port) && port != 0
            ? port : null;
    }
}
