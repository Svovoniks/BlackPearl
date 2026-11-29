using System.Net;
using System.Net.Sockets;

namespace BlackPearl.Core;

public enum TmdbRelayState
{
    /// <summary>TMDB answers this PC itself, or nothing has needed the relay yet.</summary>
    Direct,
    /// <summary>TMDB could not be reached from this network, and its requests now go through the room server.</summary>
    Relayed,
    /// <summary>TMDB could not be reached, and the relay was off, missing on this server, or could not be reached either.</summary>
    Unreachable,
}

/// <summary>The relay started carrying TMDB for this PC. <see cref="Failure"/> is how the direct request failed
/// (<see cref="NetworkFailure.Describe"/>), and <see cref="Dns"/> what this PC's resolver said TMDB's API is: "public",
/// "private", "loopback", "unspecified" (0.0.0.0) or "none". Fixed codes only, no addresses.</summary>
public sealed record TmdbRelayReport(string Failure, string Dns);

/// <summary>
/// TMDB through the room server, for networks that block it (METADATA.md, "When TMDB is blocked"). A request to TMDB's API or
/// images that fails without reaching TMDB is sent again through the server's relay (BlackPearl.Server's TmdbRelay.cs), and
/// once that works, TMDB's requests go through the relay for the next hour before TMDB is tried directly again. A request the
/// relay can't carry goes to TMDB directly. Nothing goes through the relay while TMDB answers, or while Settings turns it off.
/// </summary>
public static class TmdbRelay
{
    /// <summary>Set on every answer the relay gives about TMDB. An answer without it is from a server that has no relay.</summary>
    public const string Header = "X-BlackPearl-Relay";
    /// <summary>The header's value when the server could not reach TMDB either: no help, so read as no relay.</summary>
    public const string Unreachable = "unreachable";
    // How long the relay is used once it has worked, and how long it is left alone once it hasn't.
    internal static TimeSpan Stick { get; set; } = TimeSpan.FromHours(1);
    internal static TimeSpan Rest { get; set; } = TimeSpan.FromMinutes(5);
    private static readonly object gate = new();
    private static string? server;
    private static bool allowed = true, reported;
    private static long relayUntil, restUntil;

    public static TmdbRelayState State { get; private set; }
    /// <summary>The room server the relay is on, as <see cref="Configure"/> set it.</summary>
    public static string? Server { get { lock (gate) return server; } }
    /// <summary>Whether the relay may be used, as <see cref="Configure"/> set it.</summary>
    public static bool Allowed { get { lock (gate) return allowed; } }
    /// <summary>Raised on any thread when <see cref="State"/> changes.</summary>
    public static event Action? Changed;
    /// <summary>Called once an app run, the first time the relay carries TMDB. The desktop app sends it as a crash report.</summary>
    public static Action<TmdbRelayReport>? Reports { get; set; }

    /// <summary>The room server's address and whether the relay may be used. A change starts over with TMDB directly.</summary>
    public static void Configure(string? roomServer, bool allow)
    {
        string? address = null;
        try { if (!string.IsNullOrWhiteSpace(roomServer)) address = RoomAddress.ValidateServer(roomServer); } catch (ArgumentException) { }
        lock (gate)
        {
            if (address == server && allow == allowed) return;
            server = address; allowed = allow; relayUntil = restUntil = 0;
        }
        Set(TmdbRelayState.Direct);
    }

    internal static bool Covers(Uri uri) => uri.Scheme == "https" && uri.Host is "api.themoviedb.org" or "image.tmdb.org" && uri.IsDefaultPort;
    // TMDB's API is under /3/ and its images under /t/p/, so one prefix carries both.
    private static string Through(string relay, Uri uri) => relay + "/tmdb" + uri.PathAndQuery;
    // An answer about TMDB from the relay: TMDB's own, or the relay's to come back later. Not one saying the server can't reach
    // TMDB either, which would leave Settings saying TMDB is reached through the server while every lookup fails.
    private static bool FromRelay(HttpResponseMessage response) =>
        response.Headers.TryGetValues(Header, out var values) && !values.Contains(Unreachable);
    private static bool Unreached(Exception error, CancellationToken ct) => !ct.IsCancellationRequested && NetworkFailure.Unreached(error);
    private static async Task<HttpResponseMessage> Get(HttpClient http, string url, CancellationToken ct)
    {
        using var request = new HttpRequestMessage(HttpMethod.Get, url);
        return await http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, ct);
    }

    /// <summary>Sends a GET for <paramref name="url"/>, to TMDB or through the relay as above. Relayed says which answered.
    /// When neither can be reached, the direct request's error is thrown, so it reads as before the relay.</summary>
    internal static async Task<(HttpResponseMessage Response, bool Relayed)> SendAsync(HttpClient http, string url, CancellationToken ct)
    {
        var uri = new Uri(url);
        if (!Covers(uri)) return (await Get(http, url, ct), false);
        string? relay; bool preferRelay, rested;
        lock (gate)
        {
            relay = allowed && server is not null ? Through(server, uri) : null;
            var now = Environment.TickCount64;
            preferRelay = relay is not null && now < relayUntil;
            rested = now >= restUntil;
        }
        if (preferRelay)
        {
            var relayed = await TryRelay(http, relay!, ct);
            if (relayed is not null) return (relayed, true);
            // The relay stopped working, so TMDB is tried directly, and the relay rests unless that fails too.
            lock (gate) { relayUntil = 0; restUntil = Environment.TickCount64 + (long)Rest.TotalMilliseconds; }
            rested = false;
        }
        try
        {
            var direct = await Get(http, url, ct);
            Set(TmdbRelayState.Direct);
            return (direct, false);
        }
        catch (Exception ex) when (Unreached(ex, ct))
        {
            var failure = NetworkFailure.Describe(ex);
            if (relay is null || !rested)
            {
                MetadataDiagnostics.Record("tmdb-relay", new { State = "unreachable", Failure = failure, Relay = relay is null ? "off" : "resting" });
                Set(TmdbRelayState.Unreachable);
                throw;
            }
            var relayed = await TryRelay(http, relay, ct);
            if (relayed is null)
            {
                lock (gate) restUntil = Environment.TickCount64 + (long)Rest.TotalMilliseconds;
                MetadataDiagnostics.Record("tmdb-relay", new { State = "unreachable", Failure = failure, Relay = "failed" });
                Set(TmdbRelayState.Unreachable);
                throw;
            }
            lock (gate) relayUntil = Environment.TickCount64 + (long)Stick.TotalMilliseconds;
            MetadataDiagnostics.Record("tmdb-relay", new { State = "relayed", Failure = failure });
            Set(TmdbRelayState.Relayed);
            Report(failure);
            return (relayed, true);
        }
    }

    // The relay's answer, or null when the server could not be reached, has no relay, can't reach TMDB either, or failed in
    // any other way, so the direct request's error is the one reported.
    private static async Task<HttpResponseMessage?> TryRelay(HttpClient http, string url, CancellationToken ct)
    {
        try
        {
            var response = await Get(http, url, ct);
            if (FromRelay(response)) return response;
            response.Dispose();
            return null;
        }
        catch (Exception ex) when (!ct.IsCancellationRequested && ex is HttpRequestException or IOException or OperationCanceledException) { return null; }
    }

    private static void Set(TmdbRelayState state)
    {
        lock (gate) { if (State == state) return; State = state; }
        try { Changed?.Invoke(); } catch (Exception) { }
    }

    private static void Report(string failure)
    {
        lock (gate) { if (reported || Reports is null) return; reported = true; }
        _ = Task.Run(async () =>
        {
            var dns = await Resolved("api.themoviedb.org");
            try { Reports?.Invoke(new(failure, dns)); } catch (Exception) { }
        });
    }

    // What this PC's resolver gives for a name, as a kind of address. A network that blocks by name often answers with
    // 0.0.0.0, a loopback or a private address, or with nothing.
    internal static async Task<string> Resolved(string host)
    {
        IPAddress[] addresses;
        try
        {
            using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(3));
            addresses = await Dns.GetHostAddressesAsync(host, timeout.Token);
        }
        catch (Exception ex) when (ex is SocketException or OperationCanceledException) { return "none"; }
        return Kind(addresses);
    }
    internal static string Kind(IReadOnlyCollection<IPAddress> addresses)
    {
        if (addresses.Count == 0) return "none";
        if (addresses.Any(a => a.Equals(IPAddress.Any) || a.Equals(IPAddress.IPv6Any))) return "unspecified";
        if (addresses.Any(IPAddress.IsLoopback)) return "loopback";
        if (addresses.Any(Private)) return "private";
        return "public";
    }
    private static bool Private(IPAddress address)
    {
        if (address.IsIPv4MappedToIPv6) address = address.MapToIPv4();
        if (address.AddressFamily == AddressFamily.InterNetworkV6) return address.IsIPv6LinkLocal || address.IsIPv6UniqueLocal || address.IsIPv6SiteLocal;
        var b = address.GetAddressBytes();
        return b[0] == 10 || b[0] == 172 && b[1] is >= 16 and < 32 || b[0] == 192 && b[1] == 168 || b[0] == 100 && b[1] is >= 64 and < 128 || b[0] == 169 && b[1] == 254;
    }

    // Checks start each case from TMDB directly, with the report sent again.
    internal static void ResetForCheck()
    {
        lock (gate) { relayUntil = restUntil = 0; reported = false; }
        Set(TmdbRelayState.Direct);
    }
}
