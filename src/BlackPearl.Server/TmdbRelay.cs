using System.Security.Cryptography;
using System.Text;
using System.Text.RegularExpressions;
using System.Threading.RateLimiting;
using BlackPearl.Core;

// TMDB for apps on networks that block it (Core's TmdbRelay, METADATA.md "When TMDB is blocked"). An app that could not
// reach TMDB itself asks here: /tmdb/3/... for the API and /tmdb/t/p/... for images, the same paths and query TMDB has.
// The request goes on as it came, with the app's own TMDB key, and the answer comes back as TMDB gave it. Only those two
// paths, only GET, and nothing is stored. The log gets an hourly count of requests and of addresses, never a path, query
// or address: the path names the titles in someone's library.
sealed partial class TmdbRelayService
{
    // A request already over this many bytes is cut off, matching what the app accepts (MetadataHttp).
    const long MaximumBytes = 20 * 1024 * 1024;
    // TMDB allows about 50 requests a second from one address, and every relayed app shares this server's, so the relay as a
    // whole keeps below that. A request over it waits briefly, then is told to come back (429 with Retry-After), which the
    // app's own pacing (MetadataHttp) follows.
    readonly TokenBucketRateLimiter overall = new(new()
    {
        TokenLimit = 40, TokensPerPeriod = 40, ReplenishmentPeriod = TimeSpan.FromSeconds(1), QueueLimit = 200,
        QueueProcessingOrder = QueueProcessingOrder.OldestFirst, AutoReplenishment = true,
    });
    readonly HttpClient http;
    readonly string api, images;
    readonly ILogger log;
    readonly object gate = new();
    readonly HashSet<string> addresses = [];
    long requests, failures;

    TmdbRelayService(string api, string images, ILogger log)
    {
        this.api = api.TrimEnd('/'); this.images = images.TrimEnd('/'); this.log = log;
        // Redirects are not followed: the app checks every hop itself, and this relays only TMDB's own two hosts.
        http = new HttpClient(new SocketsHttpHandler { AllowAutoRedirect = false, UseCookies = false, PooledConnectionLifetime = TimeSpan.FromMinutes(10) })
        { Timeout = TimeSpan.FromSeconds(20) };
        http.DefaultRequestHeaders.UserAgent.ParseAdd("BlackPearl-Server/relay (+https://github.com/Svovoniks/BlackPearl)");
    }

    /// <summary>The relay, or null when BLACKPEARL_TMDB_RELAY is false. BLACKPEARL_TMDB_API and BLACKPEARL_TMDB_IMAGES move
    /// it to other hosts, which checks use.</summary>
    public static TmdbRelayService? Create(Func<string, string?> config, ILogger log) =>
        !Enabled(config) ? null
            : new(config("TMDB_API") ?? "https://api.themoviedb.org", config("TMDB_IMAGES") ?? "https://image.tmdb.org", log);

    /// <summary>Whether /tmdb is served: unless BLACKPEARL_TMDB_RELAY is false. The rate limits read it too.</summary>
    public static bool Enabled(Func<string, string?> config) => !(config("TMDB_RELAY") is { } on && on.Equals("false", StringComparison.OrdinalIgnoreCase));

    // A path TMDB serves: letters, digits and . _ - between slashes, with no empty or dot-only segment.
    [GeneratedRegex(@"\A(?:/(?!\.+(?:/|\z))[A-Za-z0-9._-]+)+\z")]
    private static partial Regex PathShape();

    public async Task Serve(HttpContext context)
    {
        var response = context.Response;
        if (!HttpMethods.IsGet(context.Request.Method)) { response.StatusCode = 405; return; }
        var path = context.Request.Path.Value ?? "";
        string target; var isApi = false;
        if (path.StartsWith("/tmdb/3/", StringComparison.Ordinal) && PathShape().IsMatch(path[5..])) { target = api + path[5..] + context.Request.QueryString.Value; isApi = true; }
        else if (path.StartsWith("/tmdb/t/p/", StringComparison.Ordinal) && PathShape().IsMatch(path[5..]) && !context.Request.QueryString.HasValue) target = images + path[5..];
        else { response.StatusCode = 404; return; }
        // Marks every answer that came from TMDB, or from the relay about TMDB, so an app reads a 404 from a server without the
        // relay as "no relay here" rather than as TMDB saying a title does not exist.
        response.Headers[BlackPearl.Core.TmdbRelay.Header] = "tmdb";
        Count(context);
        try { await Relay(context, target, isApi); }
        // The app went away, such as a lookup it cancelled: nothing to answer.
        catch (Exception ex) when (ex is OperationCanceledException or IOException && context.RequestAborted.IsCancellationRequested) { }
    }

    async Task Relay(HttpContext context, string target, bool isApi)
    {
        var response = context.Response;
        using var lease = await overall.AcquireAsync(1, context.RequestAborted);
        if (!lease.IsAcquired) { response.StatusCode = 429; response.Headers.RetryAfter = "1"; return; }
        using var request = new HttpRequestMessage(HttpMethod.Get, target);
        // The API takes the app's key from its query or this header; images take none, so none is passed on to them.
        if (isApi && context.Request.Headers.Authorization is { Count: > 0 } authorization)
            request.Headers.TryAddWithoutValidation("Authorization", authorization.ToString());
        HttpResponseMessage upstream;
        try { upstream = await http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, context.RequestAborted); }
        catch (Exception ex) when (ex is HttpRequestException or TaskCanceledException && !context.RequestAborted.IsCancellationRequested)
        {
            // This server can't reach TMDB either, which the app reads as no relay rather than as a relay that works.
            Interlocked.Increment(ref failures);
            response.Headers[BlackPearl.Core.TmdbRelay.Header] = BlackPearl.Core.TmdbRelay.Unreachable;
            response.StatusCode = 502; return;
        }
        using (upstream)
        {
            var status = (int)upstream.StatusCode;
            if (status is >= 300 and < 400 || upstream.Content.Headers.ContentLength > MaximumBytes) { Interlocked.Increment(ref failures); response.StatusCode = 502; return; }
            response.StatusCode = status;
            if (upstream.Content.Headers.ContentType is { } type) response.ContentType = type.ToString();
            if (upstream.Content.Headers.ContentLength is { } length) response.ContentLength = length;
            if (upstream.Headers.RetryAfter is { } retry) response.Headers.RetryAfter = retry.ToString();
            try
            {
                await using var body = await upstream.Content.ReadAsStreamAsync(context.RequestAborted);
                var buffer = new byte[32768]; long sent = 0; int read;
                while ((read = await body.ReadAsync(buffer, context.RequestAborted)) > 0)
                {
                    if ((sent += read) > MaximumBytes) { Interlocked.Increment(ref failures); context.Abort(); return; }
                    await response.Body.WriteAsync(buffer.AsMemory(0, read), context.RequestAborted);
                }
            }
            // TMDB's answer broke off after it began: the status is already sent, so the connection is cut, which the app
            // reads as a failed request.
            catch (Exception ex) when (ex is HttpRequestException or IOException && !context.RequestAborted.IsCancellationRequested)
            { Interlocked.Increment(ref failures); context.Abort(); }
        }
    }
    // Addresses are kept only as hashes, and only until the hour's line is written.
    void Count(HttpContext context)
    {
        Interlocked.Increment(ref requests);
        var address = context.Connection.RemoteIpAddress?.ToString() ?? "unknown";
        var hash = Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(address)));
        lock (gate) addresses.Add(hash);
    }

    public async Task ReportHourly(CancellationToken stopping)
    {
        using var timer = new PeriodicTimer(TimeSpan.FromHours(1));
        try
        {
            while (await timer.WaitForNextTickAsync(stopping))
            {
                int people;
                lock (gate) { people = addresses.Count; addresses.Clear(); }
                var count = Interlocked.Exchange(ref requests, 0); var failed = Interlocked.Exchange(ref failures, 0);
                if (count > 0) ServerLog.TmdbRelayed(log, count, people, failed);
            }
        }
        catch (OperationCanceledException) { }
    }
}
