using System.Diagnostics;
using System.Net;
using System.Net.Sockets;
using BlackPearl.Core;

// TMDB through the room server for networks that block it: the app's fallback (Core's TmdbRelay) against stand-in hosts, then
// the server's relay (BlackPearl.Server's TmdbRelay.cs) in its own process, passing requests on to a stand-in TMDB.
static class TmdbRelayFixture
{
    const string Relay = "https://relay.example";

    // TMDB's hosts refuse connections, the way a network that blocks them does; the relay answers for them.
    private sealed class Network : HttpMessageHandler
    {
        public bool Blocked = true, RelayUp = true, RelayMarks = true, RelayCannotReach;
        public readonly List<string> Requests = [];
        public readonly List<string?> RelayAuthorization = [];
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            var uri = request.RequestUri!;
            lock (Requests) Requests.Add(uri.AbsoluteUri);
            if (uri.Host is "api.themoviedb.org" or "image.tmdb.org" or "api.tvmaze.com")
            {
                if (Blocked) throw new HttpRequestException(HttpRequestError.ConnectionError, "No connection could be made because the target machine actively refused it.",
                    new SocketException((int)SocketError.ConnectionRefused));
                return Task.FromResult(Answer(uri, relayed: false));
            }
            if (uri.Host == "relay.example")
            {
                if (!RelayUp) throw new HttpRequestException(HttpRequestError.NameResolutionError, "No such host is known.", new SocketException((int)SocketError.HostNotFound));
                lock (Requests) RelayAuthorization.Add(request.Headers.Authorization?.ToString());
                if (!RelayMarks) return Task.FromResult(new HttpResponseMessage(HttpStatusCode.NotFound));
                if (RelayCannotReach)
                {
                    var unreachable = new HttpResponseMessage(HttpStatusCode.BadGateway);
                    unreachable.Headers.Add(TmdbRelay.Header, TmdbRelay.Unreachable);
                    return Task.FromResult(unreachable);
                }
                return Task.FromResult(Answer(uri, relayed: true));
            }
            return Task.FromResult(new HttpResponseMessage(HttpStatusCode.NotFound));
        }
        private static HttpResponseMessage Answer(Uri uri, bool relayed)
        {
            var image = uri.AbsolutePath.Contains("/t/p/");
            var response = new HttpResponseMessage(HttpStatusCode.OK)
            {
                Content = image ? new ByteArrayContent(ArtworkFixture.Png)
                    : new StringContent("{\"results\":[{\"id\":7,\"name\":\"Relayed Show\",\"first_air_date\":\"2001-01-01\",\"overview\":\"\"}]}")
            };
            if (relayed) response.Headers.Add(TmdbRelay.Header, "tmdb");
            return response;
        }
        public int Count(string host) { lock (Requests) return Requests.Count(x => new Uri(x).Host == host); }
        public void Clear() { lock (Requests) { Requests.Clear(); RelayAuthorization.Clear(); } }
    }

    private static async Task<string> Get(HttpClient http, string url) => System.Text.Encoding.UTF8.GetString(await MetadataHttp.GetBytes(http, url, default));

    public static async Task Run(string sdk, string? serverDll, string directory, Action<bool, string> check)
    {
        Directory.CreateDirectory(directory);
        try
        {
            await Fallback(check);
            if (serverDll is not null) await Server(sdk, serverDll, directory, check);
        }
        finally
        {
            TmdbRelay.Configure(null, true); TmdbRelay.ResetForCheck(); TmdbRelay.Stick = TimeSpan.FromHours(1); TmdbRelay.Rest = TimeSpan.FromMinutes(5);
            try { Directory.Delete(directory, true); } catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
        }
    }

    private static async Task Fallback(Action<bool, string> check)
    {
        var network = new Network();
        using var http = new HttpClient(network);
        const string search = "https://api.themoviedb.org/3/search/tv?query=Relayed&language=en-US&api_key=fixture-key";

        // Nothing changes while TMDB answers.
        TmdbRelay.Configure(Relay, true); TmdbRelay.ResetForCheck();
        network.Blocked = false;
        await Get(http, search);
        check(network.Count("relay.example") == 0 && TmdbRelay.State == TmdbRelayState.Direct, "relay: nothing goes through the room server while TMDB answers");

        // Blocked: the same request goes through the relay, with the same path, query and key, and later ones go straight there.
        network.Blocked = true; network.Clear();
        var states = new List<TmdbRelayState>(); void Changed() { lock (states) states.Add(TmdbRelay.State); }
        TmdbRelayReport? report = null; var reported = new TaskCompletionSource(); var reports = 0;
        TmdbRelay.Changed += Changed;
        TmdbRelay.Reports = r => { report = r; Interlocked.Increment(ref reports); reported.TrySetResult(); };
        try
        {
            var body = await Get(http, search);
            check(body.Contains("Relayed Show") && network.Requests.SequenceEqual([search, Relay + "/tmdb/3/search/tv?query=Relayed&language=en-US&api_key=fixture-key"]),
                "relay: a refused TMDB request is sent again through the room server with its path, query and key");
            check(TmdbRelay.State == TmdbRelayState.Relayed && states.SequenceEqual([TmdbRelayState.Relayed]), "relay: the app is told TMDB now goes through the room server");
            await Task.WhenAny(reported.Task, Task.Delay(10000));
            check(report is { Failure: "ConnectionError/ConnectionRefused" } && report.Dns is "public" or "private" or "loopback" or "unspecified" or "none",
                "relay: its first use is reported once with how TMDB failed and what kind of address its name gave, as fixed codes");
            network.Clear();
            await Get(http, "https://api.themoviedb.org/3/tv/7?language=en-US&api_key=fixture-key");
            check(network.Requests.SequenceEqual([Relay + "/tmdb/3/tv/7?language=en-US&api_key=fixture-key"]), "relay: once it works, TMDB requests go straight to it rather than waiting on TMDB first");
            network.Clear();
            var poster = await MetadataHttp.GetImage(http, "https://image.tmdb.org/t/p/w500/poster.png", default);
            check(poster.SequenceEqual(ArtworkFixture.Png) && network.Requests.SequenceEqual([Relay + "/tmdb/t/p/w500/poster.png"]), "relay: TMDB images go through it under /tmdb/t/p");
            network.Clear();
            var failedTvmaze = false;
            try { await Get(http, "https://api.tvmaze.com/singlesearch/shows?q=Relayed"); } catch (HttpRequestException) { failedTvmaze = true; }
            check(failedTvmaze && network.Count("relay.example") == 0, "relay: other providers never go through it");
            // Starting over (a new server, say) and needing the relay again sends no second report in the same app run.
            TmdbRelay.Configure(Relay, false); TmdbRelay.Configure(Relay, true); network.Clear();
            await Get(http, search);
            await Task.Delay(500);
            check(TmdbRelay.State == TmdbRelayState.Relayed && network.Count("api.themoviedb.org") == 1 && reports == 1, "relay: needing it again in the same run is not reported again");
        }
        finally { TmdbRelay.Changed -= Changed; TmdbRelay.Reports = null; }

        // A key sent as a header (a read access token) goes to the relay as well.
        using (var tokenClient = new MetadataClient("eyJ.fixture-token", network))
        {
            network.Clear();
            var matches = await tokenClient.SearchAsync("Relayed Token", true);
            check(matches.Count > 0 && network.RelayAuthorization.All(x => x == "Bearer eyJ.fixture-token") && network.RelayAuthorization.Count > 0,
                "relay: a personal read access token reaches the relay in its header");
        }

        // The relay goes away while in use: TMDB is tried directly, and if that fails too the direct error is what's thrown.
        TmdbRelay.ResetForCheck(); network.Clear(); network.Blocked = true;
        await Get(http, search);
        network.RelayUp = false; network.Clear();
        Exception? lost = null;
        try { await Get(http, search); } catch (Exception ex) { lost = ex; }
        check(lost is HttpRequestException { HttpRequestError: HttpRequestError.ConnectionError } && network.Count("api.themoviedb.org") == 1 && TmdbRelay.State == TmdbRelayState.Unreachable,
            "relay: when the relay stops answering, TMDB is tried directly and its own error is reported");
        network.Clear();
        try { await Get(http, search); } catch (HttpRequestException) { }
        check(network.Count("relay.example") == 0 && network.Count("api.themoviedb.org") == 1, "relay: a relay that failed rests rather than doubling every request");
        network.RelayUp = true;

        // A server without the relay answers 404 without its header: that must not read as TMDB saying a title does not exist.
        TmdbRelay.ResetForCheck(); network.RelayMarks = false; network.Clear();
        Exception? missing = null;
        try { await Get(http, search); } catch (Exception ex) { missing = ex; }
        check(missing is HttpRequestException { StatusCode: null, HttpRequestError: HttpRequestError.ConnectionError } && TmdbRelay.State == TmdbRelayState.Unreachable,
            "relay: a server without it is read as no relay, not as TMDB's 404");
        network.RelayMarks = true;

        // A server that can't reach TMDB either is no help: read as no relay, so Settings never claims it works.
        TmdbRelay.ResetForCheck(); network.RelayCannotReach = true; network.Clear();
        Exception? neither = null;
        try { await Get(http, search); } catch (Exception ex) { neither = ex; }
        check(neither is HttpRequestException { StatusCode: null, HttpRequestError: HttpRequestError.ConnectionError } && TmdbRelay.State == TmdbRelayState.Unreachable,
            "relay: a server that can't reach TMDB either is read as no relay, and the direct error is reported");
        network.RelayCannotReach = false;

        // A request that reached TMDB is not relayed, whatever it answered.
        TmdbRelay.ResetForCheck(); network.Clear(); network.Blocked = false;
        await Get(http, "https://api.themoviedb.org/3/tv/1?api_key=fixture-key");
        check(network.Count("relay.example") == 0, "relay: TMDB that answers is never relayed");

        // Turned off, or with no server, nothing goes to the relay.
        network.Blocked = true;
        TmdbRelay.Configure(Relay, false); network.Clear();
        try { await Get(http, search); } catch (HttpRequestException) { }
        check(network.Count("relay.example") == 0 && TmdbRelay.State == TmdbRelayState.Unreachable, "relay: turned off in Settings, nothing goes through the room server");
        TmdbRelay.Configure(Relay, true);
        check(TmdbRelay.State == TmdbRelayState.Direct, "relay: changing the setting or server starts over with TMDB directly");

        // Cancelled requests are not retried through the relay.
        TmdbRelay.ResetForCheck(); network.Clear();
        using (var cancelled = new CancellationTokenSource())
        {
            cancelled.Cancel();
            try { await MetadataHttp.GetBytes(http, search, cancelled.Token); } catch (OperationCanceledException) { }
        }
        check(network.Count("relay.example") == 0, "relay: a cancelled lookup is not sent again through the relay");

        check(NetworkFailure.Describe(new HttpRequestException(HttpRequestError.NameResolutionError, "x", new SocketException((int)SocketError.HostNotFound))) == "NameResolutionError/HostNotFound" &&
            NetworkFailure.Describe(new TaskCanceledException("timeout", new TimeoutException())) == "Timeout" &&
            NetworkFailure.Describe(new HttpRequestException(HttpRequestError.SecureConnectionError, "x")) == "SecureConnectionError" &&
            NetworkFailure.Unreached(new HttpRequestException(HttpRequestError.SecureConnectionError, "x")) &&
            !NetworkFailure.Unreached(new HttpRequestException("x", null, HttpStatusCode.NotFound)),
            "relay: failures are told apart by fixed codes, and a cut secure connection counts as not reaching TMDB");
        check(TmdbRelay.Kind([IPAddress.Parse("0.0.0.0")]) == "unspecified" && TmdbRelay.Kind([IPAddress.Loopback]) == "loopback" &&
            TmdbRelay.Kind([IPAddress.Parse("10.1.2.3")]) == "private" && TmdbRelay.Kind([IPAddress.Parse("192.168.0.9")]) == "private" &&
            TmdbRelay.Kind([IPAddress.Parse("13.224.1.1")]) == "public" && TmdbRelay.Kind([]) == "none",
            "relay: the resolver's answer is reported only as a kind of address");
    }

    // The server's relay, passing requests on to a stand-in TMDB.
    private static async Task Server(string sdk, string serverDll, string directory, Action<bool, string> check)
    {
        static int FreePort() { using var l = new TcpListener(IPAddress.Loopback, 0); l.Start(); return ((IPEndPoint)l.LocalEndpoint).Port; }
        var upstreamUrl = $"http://localhost:{FreePort()}/";
        using var upstream = new HttpListener(); upstream.Prefixes.Add(upstreamUrl); upstream.Start();
        var seen = new List<(string Path, string? Authorization, string? Query)>();
        using var stopping = new CancellationTokenSource();
        var serving = Task.Run(async () =>
        {
            while (!stopping.IsCancellationRequested)
            {
                HttpListenerContext context;
                try { context = await upstream.GetContextAsync(); } catch (Exception) { return; }
                var path = context.Request.Url!.AbsolutePath;
                lock (seen) seen.Add((path, context.Request.Headers["Authorization"], context.Request.Url.Query));
                var response = context.Response;
                if (path == "/3/moved") { response.StatusCode = 302; response.RedirectLocation = "https://example.org/"; }
                else if (path == "/3/missing") { response.StatusCode = 404; Write(response, "application/json", "{\"status_code\":34}"u8.ToArray()); }
                else if (path.StartsWith("/t/p/")) Write(response, "image/png", ArtworkFixture.Png);
                else Write(response, "application/json;charset=utf-8", "{\"results\":[{\"id\":9,\"name\":\"Server Relayed\",\"first_air_date\":\"2002-02-02\",\"overview\":\"\"}]}"u8.ToArray());
                response.Close();
            }
            static void Write(HttpListenerResponse response, string type, byte[] body) { response.ContentType = type; response.ContentLength64 = body.Length; response.OutputStream.Write(body); }
        });

        async Task<(Process Process, string Url)> Start(bool on, string? api = null)
        {
            var url = $"http://localhost:{FreePort()}";
            var start = new ProcessStartInfo(sdk) { UseShellExecute = false, CreateNoWindow = true, RedirectStandardOutput = true, RedirectStandardError = true };
            start.Environment["BLACKPEARL_DATA"] = Path.Combine(directory, on ? "server" : "server-off");
            start.Environment["BLACKPEARL_TMDB_API"] = api ?? upstreamUrl; start.Environment["BLACKPEARL_TMDB_IMAGES"] = upstreamUrl;
            if (!on) start.Environment["BLACKPEARL_TMDB_RELAY"] = "false";
            start.ArgumentList.Add(serverDll); start.ArgumentList.Add("--urls"); start.ArgumentList.Add(url);
            var process = Process.Start(start)!;
            _ = process.StandardOutput.ReadToEndAsync(); _ = process.StandardError.ReadToEndAsync();
            using var probe = new HttpClient();
            for (var i = 0; i < 100; i++) { try { if ((await probe.GetAsync(url + "/health")).IsSuccessStatusCode) break; } catch (HttpRequestException) { } await Task.Delay(200); }
            return (process, url);
        }

        var (server, relay) = await Start(on: true);
        try
        {
            using var http = new HttpClient();
            using (var health = System.Text.Json.JsonDocument.Parse(await http.GetStringAsync(relay + "/health")))
                check(health.RootElement.GetProperty("tmdbRelay").GetBoolean(), "relay server: /health says it relays TMDB");

            using var search = new HttpRequestMessage(HttpMethod.Get, relay + "/tmdb/3/search/tv?query=A%20B&api_key=k1");
            search.Headers.Authorization = new("Bearer", "token-1");
            using var answered = await http.SendAsync(search);
            var body = await answered.Content.ReadAsStringAsync();
            (string Path, string? Authorization, string? Query) last;
            lock (seen) last = seen[^1];
            check(answered.StatusCode == HttpStatusCode.OK && body.Contains("Server Relayed") && answered.Headers.Contains(TmdbRelay.Header) &&
                answered.Content.Headers.ContentType?.MediaType == "application/json" && last == ("/3/search/tv", "Bearer token-1", "?query=A%20B&api_key=k1"),
                "relay server: an API request reaches TMDB with its path, query and key, and TMDB's answer comes back marked");

            using var missing = await http.GetAsync(relay + "/tmdb/3/missing?api_key=k1");
            check(missing.StatusCode == HttpStatusCode.NotFound && missing.Headers.Contains(TmdbRelay.Header) && (await missing.Content.ReadAsStringAsync()).Contains("34"),
                "relay server: TMDB's own errors pass through as TMDB gave them");

            using var image = new HttpRequestMessage(HttpMethod.Get, relay + "/tmdb/t/p/w500/poster.png");
            image.Headers.Authorization = new("Bearer", "token-1");
            using var picture = await http.SendAsync(image);
            lock (seen) last = seen[^1];
            check(picture.IsSuccessStatusCode && (await picture.Content.ReadAsByteArrayAsync()).SequenceEqual(ArtworkFixture.Png) && last is ("/t/p/w500/poster.png", null, ""),
                "relay server: images pass through, and no key goes on to the image host");

            using var moved = await http.GetAsync(relay + "/tmdb/3/moved");
            check(moved.StatusCode == HttpStatusCode.BadGateway, "relay server: TMDB redirects are not passed on");

            int before; lock (seen) before = seen.Count;
            var refused = new List<HttpStatusCode>();
            foreach (var path in new[] { "/tmdb/3/../admin", "/tmdb/3/a//b", "/tmdb/other/x", "/tmdb/t/p/w500/x.png?q=1", "/tmdb/3/a%2Fb", "/tmdb" })
            {
                using var reply = await http.GetAsync(relay + path);
                refused.Add(reply.StatusCode);
                check(!reply.Headers.Contains(TmdbRelay.Header), "relay server: a path it doesn't relay is not marked as TMDB's answer: " + path);
            }
            using var post = await http.PostAsync(relay + "/tmdb/3/search/tv", new StringContent(""));
            int after; lock (seen) after = seen.Count;
            check(refused.All(x => x == HttpStatusCode.NotFound) && post.StatusCode == HttpStatusCode.MethodNotAllowed && after == before,
                "relay server: only GETs for TMDB's API and image paths are passed on");

            // A library scan relays many requests a second; the room service's own limit is 30 a minute.
            var burst = await Task.WhenAll(Enumerable.Range(0, 50).Select(i => http.GetAsync(relay + "/tmdb/3/tv/" + i + "?api_key=k1")));
            check(burst.All(x => x.IsSuccessStatusCode), "relay server: 50 relayed requests at once are not turned away by the room service's limit");
            foreach (var reply in burst) reply.Dispose();
            using (var stillRooms = await http.GetAsync(relay + "/health")) check(stillRooms.IsSuccessStatusCode, "relay server: relayed requests don't use up the address's room service allowance");
            // Past the address's allowance, the relay still answers as the relay, so apps sharing an address back off rather than
            // taking it for a server without one.
            var flood = await Task.WhenAll(Enumerable.Range(0, 200).Select(i => http.GetAsync(relay + "/tmdb/3/tv/" + i + "?api_key=k1")));
            check(flood.Any(x => x.StatusCode == HttpStatusCode.TooManyRequests) &&
                flood.Where(x => x.StatusCode == HttpStatusCode.TooManyRequests).All(x => x.Headers.Contains(TmdbRelay.Header) && x.Headers.RetryAfter is not null),
                "relay server: requests over the address's limit are turned away marked as the relay's, with when to come back");
            foreach (var reply in flood) reply.Dispose();
            await Task.Delay(2500);

            // The app end to end: TMDB refused, the relay on this server carries the search.
            using var blocked = new BlockedTmdb();
            TmdbRelay.Configure(relay, true); TmdbRelay.ResetForCheck();
            using var client = new MetadataClient("fixture-key-for-relay", blocked);
            var matches = await client.SearchAsync("Server Relayed", true);
            check(matches.Any(x => x.Title == "Server Relayed") && blocked.Refused > 0 && TmdbRelay.State == TmdbRelayState.Relayed,
                "relay server: an app whose network refuses TMDB finds titles through its room server");
        }
        finally { try { server.Kill(true); } catch (Exception) { } server.Dispose(); }

        // A server that can't reach TMDB either says so, which the app reads as no relay.
        var (stranded, strandedUrl) = await Start(on: true, api: $"http://localhost:{FreePort()}/");
        try
        {
            using var http = new HttpClient();
            using var reply = await http.GetAsync(strandedUrl + "/tmdb/3/search/tv?query=x");
            check(reply.StatusCode == HttpStatusCode.BadGateway && reply.Headers.TryGetValues(TmdbRelay.Header, out var marks) && marks.Single() == TmdbRelay.Unreachable,
                "relay server: when it can't reach TMDB either, it answers 502 marked as unreachable");

        }
        finally { try { stranded.Kill(true); } catch (Exception) { } stranded.Dispose(); }

        var (off, offUrl) = await Start(on: false);
        try
        {
            using var http = new HttpClient();
            using (var health = System.Text.Json.JsonDocument.Parse(await http.GetStringAsync(offUrl + "/health")))
                check(!health.RootElement.GetProperty("tmdbRelay").GetBoolean(), "relay server: BLACKPEARL_TMDB_RELAY=false turns it off and /health says so");
            using var reply = await http.GetAsync(offUrl + "/tmdb/3/search/tv?query=x");
            check(reply.StatusCode == HttpStatusCode.NotFound && !reply.Headers.Contains(TmdbRelay.Header), "relay server: turned off, it answers as a server without one");
        }
        finally { try { off.Kill(true); } catch (Exception) { } off.Dispose(); }
        stopping.Cancel(); upstream.Stop(); await Task.WhenAny(serving, Task.Delay(2000));
    }

    // Refuses TMDB's hosts and passes everything else, such as the local relay, on to the network.
    private sealed class BlockedTmdb() : DelegatingHandler(new HttpClientHandler())
    {
        public int Refused;
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            if (request.RequestUri!.Host is "api.themoviedb.org" or "image.tmdb.org")
            {
                Interlocked.Increment(ref Refused);
                throw new HttpRequestException(HttpRequestError.ConnectionError, "refused", new SocketException((int)SocketError.ConnectionRefused));
            }
            return base.SendAsync(request, ct);
        }
    }
}
