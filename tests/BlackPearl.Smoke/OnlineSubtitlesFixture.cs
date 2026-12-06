using System.Net;
using System.Numerics;
using System.Text;
using System.Text.Json.Nodes;
using BlackPearl.Core;

// Online subtitles from OpenSubtitles.com, against a stand-in for its API: how a video is looked up, how results are
// ordered and named, and what the user is told when a download is refused.
static class OnlineSubtitlesFixture
{
    public static async Task Run(string root, Action<bool, string> check)
    {
        Directory.CreateDirectory(root);
        HashChecks(root, check);
        ParseAndRankChecks(check);
        SaveChecks(root, check);
        await ClientChecks(root, check);
    }

    static void HashChecks(string root, Action<bool, string> check)
    {
        var zeros = Path.Combine(root, "zeros.mkv");
        File.WriteAllBytes(zeros, new byte[131072]);
        check(OnlineSubtitles.MovieHash(zeros) == "0000000000020000", "the hash of an empty file is its length");
        // Worked out separately, as the sum of the length and every 64-bit word in the first and last 64 KiB.
        var bytes = new byte[300_001]; new Random(7).NextBytes(bytes);
        var file = Path.Combine(root, "random.mkv"); File.WriteAllBytes(file, bytes);
        var sum = new BigInteger(bytes.Length);
        foreach (var start in new[] { 0, bytes.Length - 65536 })
            for (var i = start; i < start + 65536; i += 8) sum += BitConverter.ToUInt64(bytes, i);
        check(OnlineSubtitles.MovieHash(file) == ((ulong)(sum % BigInteger.Pow(2, 64))).ToString("x16"), "the hash adds the length and the first and last 64 KiB, wrapping at 64 bits");
        var small = Path.Combine(root, "small.mkv"); File.WriteAllBytes(small, new byte[1000]);
        check(OnlineSubtitles.MovieHash(small) is null && OnlineSubtitles.MovieHash(Path.Combine(root, "missing.mkv")) is null, "a file too small to hash, or missing, has no hash");
    }

    static JsonObject Result(string id, string file, string language, string release, int downloads, bool hash = false, bool hi = false, bool forced = false,
        bool machine = false, bool trusted = false, int files = 1) => new()
    {
        ["id"] = id, ["type"] = "subtitle",
        ["attributes"] = new JsonObject
        {
            ["subtitle_id"] = id, ["language"] = language, ["download_count"] = downloads, ["hearing_impaired"] = hi, ["foreign_parts_only"] = forced,
            ["machine_translated"] = machine, ["ai_translated"] = false, ["from_trusted"] = trusted, ["moviehash_match"] = hash, ["fps"] = 23.976,
            ["release"] = release, ["upload_date"] = "2019-06-15T21:59:52Z", ["uploader"] = new JsonObject { ["name"] = "someone" },
            ["feature_details"] = new JsonObject { ["title"] = "Pilot", ["parent_title"] = "Breaking Bad", ["season_number"] = 1, ["episode_number"] = 1, ["year"] = 2008 },
            ["files"] = new JsonArray(Enumerable.Range(0, files).Select(n => (JsonNode)new JsonObject { ["file_id"] = int.Parse(file) + n, ["cd_number"] = n + 1, ["file_name"] = release }).ToArray())
        }
    };

    static void ParseAndRankChecks(Action<bool, string> check)
    {
        var body = new JsonObject { ["data"] = new JsonArray(
            Result("1", "11", "en", "Breaking.Bad.S01E01.720p.BluRay.x264-DEMAND", 900),
            Result("2", "12", "ru", "Breaking.Bad.S01E01.720p.BluRay.x264-DEMAND", 50, hash: true),
            Result("3", "13", "en", "Breaking.Bad.S01E01.HDTV.XviD-FQM", 5000),
            Result("4", "14", "en", "Breaking.Bad.S01E01.WEB", 100_000, machine: true),
            Result("5", "15", "pt-br", "Breaking.Bad.S01E01.720p", 10),
            Result("6", "16", "en", "Breaking.Bad.S01E01.CD", 10, files: 2),
            Result("7", "17", "en", "Breaking.Bad.S01E01.720p.BluRay.x264-DEMAND", 30, hash: true),
            Result("8", "18", "en", "Breaking.Bad.S01E01.720p.BluRay.x264-DEMAND", 99_999, forced: true),
            Result("9", "19", "xx-unknown", "Nothing", 1),
            new JsonObject { ["id"] = "10", ["attributes"] = new JsonObject { ["language"] = 5, ["files"] = "none" } }) };
        var parsed = OpenSubtitlesClient.Parse(body).ToArray();
        check(parsed.Length == 7 && parsed.All(x => x.FileId != "16" && x.FileId != "19"),
            "a subtitle split over two files, one in an unknown language and a malformed one are left out");
        var brazilian = parsed.Single(x => x.FileId == "15");
        check(brazilian.Language == "pt" && brazilian.Variant == "pt-BR", "Brazilian Portuguese is Portuguese, named pt-BR");
        check(parsed.Single(x => x.FileId == "12") is { MatchesFile: true, Fps: 23.976, Uploader: "someone", Feature: "Breaking Bad S01E01" },
            "a result says whether it was made for this file, its frame rate, uploader and episode");

        var ranked = OnlineSubtitles.Rank(parsed, ["en", "ru"], @"D:\Shows\Breaking.Bad.S01E01.720p.BluRay.x264-DEMAND.mkv").Select(x => x.FileId).ToArray();
        check(ranked.SequenceEqual(["17", "11", "13", "18", "14", "12", "15"]),
            "English first, made for this file first, then the closest release name, forced-only and machine-translated last, then Russian, then other languages: " + string.Join(",", ranked));
        check(OnlineSubtitles.Rank(parsed.Concat(parsed), ["en"], null).Count == parsed.Length, "a file listed twice is offered once");

        var path = OpenSubtitlesClient.SearchPath(new Dictionary<string, string> { ["query"] = "Breaking Bad", ["type"] = "episode", ["languages"] = "en,ru", ["episode_number"] = "1" });
        check(path == "subtitles?episode_number=1&languages=en%2Cru&query=breaking+bad&type=episode",
            "search parameters are sorted, lower case and use + for spaces, as OpenSubtitles requires without a redirect: " + path);
        check(OpenSubtitlesClient.ProviderLanguages("pt").SequenceEqual(["pt-pt", "pt-br"]) && OpenSubtitlesClient.ProviderLanguages("zh").SequenceEqual(["zh-cn", "zh-tw"]),
            "Portuguese and Chinese ask for both of their regional variants");

        var episode = SubtitleSearch.For(new MediaItem("e", @"D:\Shows\Frieren 05.mkv", "Frieren 05", "Anime", Series: "Frieren", Season: 1, Episode: 5,
            ProviderIds: new() { ["tmdb"] = "209867" }), ["en"]);
        check(episode is { IsEpisode: true, Season: 1, Episode: 5, TmdbId: "209867", DefaultQuery: "Frieren S01E05" }, "an episode is looked up by its show, season and episode");
        var film = SubtitleSearch.For(new MediaItem("f", @"D:\Films\Dune.mkv", "Dune", "Movie", Year: 2021, ProviderTitle: "Dune: Part One", ProviderIds: new() { ["imdb"] = "tt1160419" }), ["en"]);
        check(film is { IsEpisode: false, ImdbId: "tt1160419", DefaultQuery: "Dune: Part One (2021)" }, "a film is looked up by its own identity and provider title");
    }

    static void SaveChecks(string root, Action<bool, string> check)
    {
        var folder = Path.Combine(root, "save"); Directory.CreateDirectory(folder);
        var video = Path.Combine(folder, "Movie (2020).mkv"); File.WriteAllBytes(video, []);
        var english = new OnlineSubtitle("OpenSubtitles", "1", "11", "en", "en", "Movie", 1);
        var text = Encoding.UTF8.GetBytes("1\r\n00:00:01,000 --> 00:00:02,000\r\nHello\r\n");
        var first = OnlineSubtitles.Save(video, english, new SubtitleDownload(text, "Movie.srt"), Path.Combine(root, "fallback"));
        check(first == (Path.Combine(folder, "Movie (2020).en.srt"), true), "a download is saved beside the video, named with its language: " + first.Path);
        check(SubtitleFiles.Language(first.Path) == "en" && SubtitleFiles.VlcSidecars(video).Contains(first.Path), "the saved file's name gives its language, and VLC loads it with the video");
        check(OnlineSubtitles.Save(video, english, new SubtitleDownload(text, "Movie.srt"), Path.Combine(root, "fallback")).Path == first.Path,
            "downloading the same subtitles again reuses the saved file");
        var second = OnlineSubtitles.Save(video, english, new SubtitleDownload([.. text, 33], "Movie.srt"), Path.Combine(root, "fallback"));
        check(second.Path == Path.Combine(folder, "Movie (2020).en.2.srt") && SubtitleFiles.Language(second.Path) == "en", "other subtitles in a taken name get a number and keep their language");
        var forced = OnlineSubtitles.Save(video, english with { FileId = "12", Variant = "pt-BR", Language = "pt", ForcedOnly = true }, new SubtitleDownload(text, "x.ass"), Path.Combine(root, "fallback"));
        check(Path.GetFileName(forced.Path) == "Movie (2020).pt-BR.forced.ass" && SubtitleFiles.Language(forced.Path) == "pt", "forced subtitles say so, keep their region and format");
        var hi = OnlineSubtitles.SavePath(video, english with { HearingImpaired = true }, ".SRT");
        check(Path.GetFileName(hi) == "Movie (2020).en.sdh.srt", "subtitles for the hard of hearing are marked SDH");
        check(Path.GetFileName(OnlineSubtitles.SavePath(Path.Combine(folder, "Other.mkv"), english, "..\\x")) == "Other.en.srt", "a provider's file name can't choose an odd extension");

        // A folder that can't be written: here, a "folder" that is a file.
        var blocked = Path.Combine(root, "not-a-folder"); File.WriteAllText(blocked, "");
        var away = OnlineSubtitles.Save(Path.Combine(blocked, "Film.mkv"), english, new SubtitleDownload(text, "Film.srt"), Path.Combine(root, "fallback"));
        check(!away.BesideVideo && away.Path.StartsWith(Path.Combine(root, "fallback")) && File.Exists(away.Path) && Path.GetFileName(away.Path) == "Film.en.srt",
            "where the video's folder can't be written, the subtitles go to the app's own folder");
    }

    sealed class Api : HttpMessageHandler
    {
        public readonly List<(string Method, string Url, string? Key, string? Auth, string? Agent, string? Body)> Requests = [];
        public Func<HttpRequestMessage, string, HttpResponseMessage?>? Respond;
        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken ct)
        {
            var body = request.Content is null ? null : await request.Content.ReadAsStringAsync(ct);
            Requests.Add((request.Method.Method, request.RequestUri!.AbsoluteUri, request.Headers.TryGetValues("Api-Key", out var key) ? key.Single() : null,
                request.Headers.Authorization?.ToString(), request.Headers.UserAgent.ToString(), body));
            return Respond?.Invoke(request, body ?? "") ?? new HttpResponseMessage(HttpStatusCode.NotFound);
        }
    }
    static HttpResponseMessage Json(JsonNode body, HttpStatusCode status = HttpStatusCode.OK) =>
        new(status) { Content = new StringContent(body.ToJsonString(), Encoding.UTF8, "application/json") };

    static async Task ClientChecks(string root, Action<bool, string> check)
    {
        var video = Path.Combine(root, "Breaking.Bad.S01E01.mkv"); File.WriteAllBytes(video, new byte[131072]);
        var search = new SubtitleSearch("Breaking Bad", ["en", "pt", "off"], video, 2008, 1, 1, "1396", "tt0903747", true);

        // Searched by identity; nothing found there falls back to the title, season and episode.
        var api = new Api();
        api.Respond = (request, _) => request.RequestUri!.Query.Contains("parent_tmdb_id")
            ? Json(new JsonObject { ["data"] = new JsonArray() })
            : Json(new JsonObject { ["data"] = new JsonArray(Result("1", "11", "en", "Breaking.Bad.S01E01", 10)) });
        using (var client = new OpenSubtitlesClient("abcDEF123", http: new HttpClient(api)))
        {
            var found = await client.SearchAsync(search, CancellationToken.None);
            check(found.Count == 1 && api.Requests.Count == 2, "a show OpenSubtitles doesn't know by id is searched by name");
            var (first, second) = (api.Requests[0], api.Requests[1]);
            check(first.Url == "https://api.opensubtitles.com/api/v1/subtitles?episode_number=1&languages=en%2Cpt-br%2Cpt-pt&moviehash=0000000000020000&parent_tmdb_id=1396&season_number=1&type=episode",
                "an episode is searched by its show's TMDB id, season, episode, file hash and the user's languages: " + first.Url);
            check(second.Url.Contains("query=breaking+bad") && second.Url.Contains("season_number=1") && !second.Url.Contains("tmdb"), "the fallback searches the show's name with the episode");
            check(first.Key == "abcDEF123" && first.Agent!.StartsWith("BlackPearl v") && first.Auth is null, "requests carry the key and name BlackPearl, without a sign-in");
        }
        api.Requests.Clear();
        api.Respond = (_, _) => Json(new JsonObject { ["data"] = new JsonArray(Result("1", "11", "en", "x", 1)) });
        using (var client = new OpenSubtitlesClient("abcDEF123", http: new HttpClient(api)))
        {
            await client.SearchAsync(search with { Query = "Breaking Bad pilot" }, CancellationToken.None);
            check(api.Requests.Single().Url.Contains("query=breaking+bad+pilot") && !api.Requests[0].Url.Contains("type=") && !api.Requests[0].Url.Contains("tmdb"),
                "the user's own search text replaces the identity");
            api.Requests.Clear();
            await client.SearchAsync(search with { Query = "Во все тяжкие s02e10" }, CancellationToken.None);
            check(api.Requests.Single().Url.EndsWith("episode_number=10&languages=en%2Cpt-br%2Cpt-pt&moviehash=0000000000020000&query=%D0%B2%D0%BE+%D0%B2%D1%81%D0%B5+%D1%82%D1%8F%D0%B6%D0%BA%D0%B8%D0%B5&season_number=2&type=episode"),
                "typed text names an episode as S02E10, which is searched as a season and episode: " + api.Requests[0].Url);
            api.Requests.Clear();
            await client.SearchAsync(search with { Query = "Dune (2021)", FilePath = null }, CancellationToken.None);
            check(api.Requests.Single().Url.EndsWith("languages=en%2Cpt-br%2Cpt-pt&query=dune&year=2021"), "typed text ending in a year searches that year: " + api.Requests[0].Url);
            api.Requests.Clear();
            await client.SearchAsync(new SubtitleSearch("Dune", ["en"], null, 2021, ImdbId: "tt1160419"), CancellationToken.None);
            check(api.Requests.Single().Url.EndsWith("imdb_id=1160419&languages=en&type=movie"), "a film without a TMDB id is searched by its IMDb number: " + api.Requests[0].Url);
        }

        // Downloads: a link from the API, then the file from it, without the API's key.
        var subtitle = new OnlineSubtitle("OpenSubtitles", "1", "4982777", "en", "en", "Breaking.Bad.S01E01", 10);
        api.Requests.Clear();
        api.Respond = (request, body) => request.RequestUri!.AbsolutePath switch
        {
            "/api/v1/login" => Json(new JsonObject { ["token"] = "TOKEN", ["base_url"] = "vip-api.opensubtitles.com", ["user"] = new JsonObject { ["allowed_downloads"] = 20, ["level"] = "Sub leecher" } }),
            "/api/v1/infos/user" => Json(new JsonObject { ["data"] = new JsonObject { ["remaining_downloads"] = 19 } }),
            "/api/v1/download" => Json(new JsonObject { ["link"] = "https://www.opensubtitles.com/download/abc/subfile/x.srt", ["file_name"] = "Breaking.Bad.S01E01.srt", ["remaining"] = 18, ["reset_time"] = "5 hours" }),
            "/download/abc/subfile/x.srt" => new HttpResponseMessage(HttpStatusCode.OK) { Content = new ByteArrayContent("1\n00:00:01,000 --> 00:00:02,000\nHi\n"u8.ToArray()) },
            _ => null
        };
        using (var client = new OpenSubtitlesClient("abcDEF123", "someone", "secret", new HttpClient(api)))
        {
            var account = await client.SignInAsync(CancellationToken.None);
            check(account == new OpenSubtitlesAccount("someone", 20, 19, "Sub leecher"), "signing in reports the account's daily downloads and how many are left");
            check(api.Requests[0].Body!.Contains("\"username\":\"someone\"") && api.Requests[1].Url.StartsWith("https://vip-api.opensubtitles.com/") && api.Requests[1].Auth == "Bearer TOKEN",
                "after signing in, requests go to the account's own address with its token");
            var download = await client.DownloadAsync(subtitle, CancellationToken.None);
            var post = api.Requests.Single(x => x.Url.EndsWith("/download"));
            var file = api.Requests.Last();
            check(post.Body == "{\"file_id\":4982777}" && post.Auth == "Bearer TOKEN" && file.Key is null && file.Auth is null,
                "a download asks for the file's link with the sign-in, and fetches the file without the key or token");
            check(download is { FileName: "Breaking.Bad.S01E01.srt", Remaining: 18, Reset: "5 hours" } && Encoding.UTF8.GetString(download.Content).Contains("Hi"),
                "a download returns the file and the downloads left today");
        }

        // A refused download says why and what helps.
        api.Respond = (_, _) => Json(new JsonObject { ["requests"] = 6, ["remaining"] = 0, ["message"] = "You have downloaded your allowed 5 subtitles for 24h.", ["reset_time"] = "03 hours and 41 minutes" }, HttpStatusCode.NotAcceptable);
        using (var client = new OpenSubtitlesClient("abcDEF123", http: new HttpClient(api)))
        {
            var refused = await Catch(() => client.DownloadAsync(subtitle, CancellationToken.None));
            check(refused is { Quota: true } && refused.Message == "You've used today's OpenSubtitles downloads. They renew in 03 hours and 41 minutes.", "a used-up allowance says when it renews: " + refused?.Message);
        }
        api.Respond = (_, _) => Json(new JsonObject { ["message"] = "You cannot consume this service" }, HttpStatusCode.Forbidden);
        using (var client = new OpenSubtitlesClient("abcDEF123", http: new HttpClient(api)))
            check((await Catch(() => client.SearchAsync(search, CancellationToken.None)))?.Message == "OpenSubtitles didn't accept BlackPearl's key: You cannot consume this service.",
                "a refused key is reported with OpenSubtitles' reason");
        // Only OpenSubtitles' own hosts may receive the sign-in's token and key.
        api.Requests.Clear();
        api.Respond = (request, _) => request.RequestUri!.AbsolutePath == "/api/v1/login"
            ? Json(new JsonObject { ["token"] = "TOKEN", ["base_url"] = "evilopensubtitles.com" })
            : Json(new JsonObject { ["data"] = new JsonObject() });
        using (var client = new OpenSubtitlesClient("abcDEF123", "someone", "secret", new HttpClient(api)))
        {
            await client.SignInAsync(CancellationToken.None);
            check(api.Requests.Skip(1).All(x => x.Url.StartsWith("https://api.opensubtitles.com/")), "a sign-in naming a host outside opensubtitles.com is not followed there");
        }
        api.Respond = (_, _) => Json(new JsonObject { ["message"] = "Invalid username/password" }, HttpStatusCode.Unauthorized);
        using (var client = new OpenSubtitlesClient("abcDEF123", "someone", "wrong", new HttpClient(api)))
            check((await Catch(() => client.SignInAsync(CancellationToken.None))) is { SignIn: true, Message: "OpenSubtitles didn't accept that username and password." }, "a wrong password is reported as such");

        var busy = 0;
        api.Respond = (_, _) => busy++ == 0
            ? new HttpResponseMessage(HttpStatusCode.TooManyRequests) { Headers = { RetryAfter = new System.Net.Http.Headers.RetryConditionHeaderValue(TimeSpan.FromMilliseconds(10)) } }
            : Json(new JsonObject { ["data"] = new JsonArray() });
        using (var client = new OpenSubtitlesClient("abcDEF123", http: new HttpClient(api)))
            check((await client.SearchAsync(search with { Query = "x" }, CancellationToken.None)).Count == 0 && busy == 2, "a request OpenSubtitles asks to slow down is sent again once");

        api.Requests.Clear();
        api.Respond = (_, _) => throw new HttpRequestException("offline");
        using (var client = new OpenSubtitlesClient("abcDEF123", http: new HttpClient(api)))
            check((await Catch(() => client.SearchAsync(search, CancellationToken.None)))?.Message.StartsWith("OpenSubtitles.com could not be reached") == true, "being offline is said plainly");
        api.Respond = (_, _) => new HttpResponseMessage(HttpStatusCode.OK) { Content = new StringContent("<html>Gateway</html>", Encoding.UTF8, "text/html") };
        using (var client = new OpenSubtitlesClient("abcDEF123", http: new HttpClient(api)))
            check((await Catch(() => client.SearchAsync(search, CancellationToken.None)))?.Message == "OpenSubtitles sent an answer BlackPearl couldn't read. Try again later.",
                "an answer that isn't OpenSubtitles' JSON, such as a proxy's page, is reported instead of thrown");
        if (!OpenSubtitlesCredentials.HasBundledKey)
            using (var client = new OpenSubtitlesClient("not a key!", http: new HttpClient(api)))
                check(!client.HasKey && (await Catch(() => client.DownloadAsync(subtitle, CancellationToken.None)))?.Message.Contains("no OpenSubtitles key") == true &&
                    (await Catch(() => client.SearchAsync(search, CancellationToken.None)))?.Message.Contains("no OpenSubtitles key") == true,
                    "without a usable key, BlackPearl says where to add one instead of sending anything");
        check(OpenSubtitlesCredentials.Normalize(" \uFEFFabcDEF123\n") == "abcDEF123" && OpenSubtitlesCredentials.Normalize("Bearer x y") is null, "a pasted key is trimmed, and a malformed one ignored");
    }

    static async Task<OnlineSubtitlesException?> Catch(Func<Task> action)
    {
        try { await action(); return null; }
        catch (OnlineSubtitlesException ex) { return ex; }
    }
}
