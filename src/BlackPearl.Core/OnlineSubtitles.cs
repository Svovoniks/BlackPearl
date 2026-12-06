using System.Buffers.Binary;
using System.Globalization;
using System.Net;
using System.Net.Http.Headers;
using System.Net.Http.Json;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using System.Text.RegularExpressions;

namespace BlackPearl.Core;

// What to look for online. A library video is found by its provider identity (a film's TMDB or IMDb id, an episode's
// show id with its season and episode), and by the hash of its file, which marks subtitles made for this very release.
// Query, when set, is the user's own search text and replaces the identity.
public record SubtitleSearch(string Title, IReadOnlyList<string> Languages, string? FilePath = null, int? Year = null, int? Season = null,
    int? Episode = null, string? TmdbId = null, string? ImdbId = null, bool IsEpisode = false, string? Query = null)
{
    public static SubtitleSearch For(MediaItem item, IReadOnlyList<string> languages)
    {
        var episode = item.Series is not null && item.Episode is not null;
        return new SubtitleSearch(episode ? item.Series! : item.ProviderTitle ?? item.Title, languages, item.Path, item.Year,
            episode ? item.Season ?? 1 : null, episode ? item.Episode : null,
            LibraryIdentity.ProviderId(item, "tmdb"), LibraryIdentity.ProviderId(item, "imdb"), episode);
    }
    // The text the search box starts with, as in "Frieren S01E05" or "Dune (2021)".
    public string DefaultQuery => IsEpisode ? $"{Title} S{Season ?? 1:00}E{Episode:00}" : Year is { } year ? $"{Title} ({year})" : Title;
}

// One subtitle file a provider offers. Language is a two-letter code; Variant keeps the provider's regional code,
// such as pt-BR, for the file name.
public record OnlineSubtitle(string Provider, string Id, string FileId, string Language, string Variant, string Release, int Downloads,
    bool HearingImpaired = false, bool ForcedOnly = false, bool MatchesFile = false, bool Trusted = false, bool MachineTranslated = false,
    double? Fps = null, string? Uploader = null, string? Feature = null, DateTimeOffset? Uploaded = null);

public record SubtitleDownload(byte[] Content, string FileName, int? Remaining = null, string? Reset = null);
public record OpenSubtitlesAccount(string User, int AllowedDownloads, int? Remaining, string Level);

// A failure to show as it is: the provider's own words where it gave some, or what went wrong reaching it.
public sealed class OnlineSubtitlesException(string message, bool quota = false, bool signIn = false) : Exception(message)
{
    public bool Quota { get; } = quota;
    public bool SignIn { get; } = signIn;
}

// The application key BlackPearl registered with OpenSubtitles.com, built in like the TMDB key. Distributed keys are
// extractable from the binary; keep the input file outside the checkout and never include the value in diagnostics.
public static class OpenSubtitlesCredentials
{
    private static readonly Lazy<string?> Bundled = new(() =>
    {
        using var stream = typeof(OpenSubtitlesCredentials).Assembly.GetManifestResourceStream("BlackPearl.OpenSubtitlesKey");
        if (stream is null) return null;
        using var reader = new StreamReader(stream);
        return Normalize(reader.ReadToEnd());
    });
    public static bool HasBundledKey => Bundled.Value is not null;
    public static string? Resolve(string? userKey) => Normalize(userKey) ?? Bundled.Value;
    // OpenSubtitles keys are 32 letters and digits; anything else is ignored rather than sent.
    public static string? Normalize(string? value) =>
        value?.Trim().Trim('﻿').Trim() is { Length: > 0 and <= 128 } key && Regex.IsMatch(key, @"\A[A-Za-z0-9_-]+\z") ? key : null;
}

internal static class JsonText
{
    // A string value, or null for anything else, so an unexpected type in a provider's answer is skipped rather than thrown.
    public static string? Text(this JsonNode? node) => node is JsonValue value && value.TryGetValue<string>(out var text) ? text : null;
}

public static class OnlineSubtitles
{
    public const string Attribution = "Subtitles from OpenSubtitles.com";

    /// <summary>
    /// The OpenSubtitles hash of a video file: its length plus the 64-bit little-endian words of its first and last
    /// 64 KiB, as a 16-digit hex number. Subtitles uploaded for this exact release carry the same hash.
    /// </summary>
    public static string? MovieHash(string path)
    {
        const int chunk = 65536;
        try
        {
            using var stream = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete, 4096, FileOptions.RandomAccess);
            var length = stream.Length;
            if (length < chunk * 2L) return null;
            var hash = unchecked((ulong)length);
            var buffer = new byte[chunk];
            foreach (var offset in new[] { 0L, length - chunk })
            {
                stream.Position = offset;
                stream.ReadExactly(buffer);
                for (var i = 0; i < chunk; i += 8) hash = unchecked(hash + BinaryPrimitives.ReadUInt64LittleEndian(buffer.AsSpan(i)));
            }
            return hash.ToString("x16", CultureInfo.InvariantCulture);
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return null; }
    }

    /// <summary>
    /// Orders results the way the user wants them: by their subtitle languages in priority order, then within a
    /// language those made for this file, those whose release name is closest to the file's, people's own (not machine)
    /// translations, full subtitles before forced-only ones, and then the most downloaded.
    /// </summary>
    public static IReadOnlyList<OnlineSubtitle> Rank(IEnumerable<OnlineSubtitle> results, IReadOnlyList<string> languages, string? filePath)
    {
        var name = filePath is null ? [] : Words(Path.GetFileNameWithoutExtension(filePath));
        int Language(OnlineSubtitle result) { var index = languages.ToList().IndexOf(result.Language); return index < 0 ? int.MaxValue : index; }
        double Closeness(OnlineSubtitle result)
        {
            if (name.Count == 0) return 0;
            var words = Words(result.Release);
            return words.Count == 0 ? 0 : (double)words.Count(name.Contains) / words.Union(name).Count();
        }
        return results.GroupBy(result => result.FileId).Select(group => group.First())
            .OrderBy(Language).ThenByDescending(result => result.MatchesFile).ThenBy(result => result.MachineTranslated).ThenBy(result => result.ForcedOnly)
            .ThenByDescending(result => Math.Round(Closeness(result), 1)).ThenByDescending(result => result.Trusted).ThenByDescending(result => result.Downloads).ToArray();
    }
    private static HashSet<string> Words(string text) =>
        Regex.Matches(text.ToLowerInvariant(), @"[\p{L}\p{N}]+").Select(match => match.Value).ToHashSet(StringComparer.Ordinal);

    /// <summary>
    /// Where a downloaded subtitle goes: beside the video, named after it with the language and what kind of subtitles
    /// they are, as in "Movie.en.srt", "Movie.pt-BR.forced.srt" or "Movie.en.sdh.srt", so VLC loads it next time and the
    /// library reads its language from the name. A name already taken gets a number, as "Movie.en.2.srt".
    /// </summary>
    public static string SavePath(string videoPath, OnlineSubtitle subtitle, string? extension, string? directory = null)
    {
        directory ??= Path.GetDirectoryName(Path.GetFullPath(videoPath))!;
        extension = extension is { Length: > 1 } ext && Regex.IsMatch(ext, @"\A\.[A-Za-z0-9]{1,8}\z") ? ext.ToLowerInvariant() : ".srt";
        var stem = Path.GetFileNameWithoutExtension(videoPath) + "." + subtitle.Variant + (subtitle.ForcedOnly ? ".forced" : subtitle.HearingImpaired ? ".sdh" : "");
        var path = Path.Combine(directory, stem + extension);
        for (var number = 2; File.Exists(path); number++) path = Path.Combine(directory, $"{stem}.{number}{extension}");
        return path;
    }

    /// <summary>
    /// Writes a downloaded subtitle beside the video, or, where that folder can't be written, into fallback. A file
    /// there with the same text is reused instead of written again. Returns the path and whether it is beside the video.
    /// </summary>
    public static (string Path, bool BesideVideo) Save(string videoPath, OnlineSubtitle subtitle, SubtitleDownload download, string fallback)
    {
        var extension = Path.GetExtension(download.FileName);
        var besideVideo = Path.GetDirectoryName(Path.GetFullPath(videoPath))!;
        foreach (var (directory, beside) in new[] { (besideVideo, true), (Path.Combine(fallback, LibraryIdentity.Hash(Path.GetFullPath(videoPath).ToUpperInvariant())), false) })
        {
            try
            {
                Directory.CreateDirectory(directory);
                var same = Directory.EnumerateFiles(directory, Path.GetFileNameWithoutExtension(videoPath) + "." + subtitle.Variant + "*")
                    .FirstOrDefault(file => new FileInfo(file).Length == download.Content.Length && File.ReadAllBytes(file).AsSpan().SequenceEqual(download.Content));
                if (same is not null) return (same, beside);
                var path = SavePath(videoPath, subtitle, extension, directory);
                var temporary = path + ".part";
                try { File.WriteAllBytes(temporary, download.Content); File.Move(temporary, path); }
                // A file that couldn't be finished leaves nothing beside the video.
                catch { try { File.Delete(temporary); } catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { } throw; }
                return (path, beside);
            }
            catch (Exception ex) when ((ex is IOException or UnauthorizedAccessException) && beside) { }
        }
        throw new IOException("The subtitles could not be saved.");
    }
}

// OpenSubtitles.com's REST API (https://opensubtitles.stoplight.io). Searching works with the application key alone;
// a download counts against a daily allowance, which is small without an account and larger for a signed-in user.
public sealed class OpenSubtitlesClient : IDisposable
{
    public const string Provider = "OpenSubtitles";
    public static readonly Uri DefaultAddress = new("https://api.opensubtitles.com/api/v1/");
    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web);
    private readonly HttpClient http;
    private readonly string? key, user, password;
    private readonly bool ownsHttp;
    private Uri address;
    private string? token;

    public OpenSubtitlesClient(string? apiKey, string? username = null, string? password = null, HttpClient? http = null, Uri? address = null)
    {
        key = OpenSubtitlesCredentials.Resolve(apiKey);
        user = string.IsNullOrWhiteSpace(username) ? null : username.Trim();
        this.password = string.IsNullOrEmpty(password) ? null : password;
        ownsHttp = http is null;
        this.http = http ?? new HttpClient(new SocketsHttpHandler { AutomaticDecompression = DecompressionMethods.All, PooledConnectionLifetime = TimeSpan.FromMinutes(5) })
            { Timeout = TimeSpan.FromSeconds(30) };
        this.address = address ?? DefaultAddress;
    }
    public bool HasKey => key is not null;
    public bool SignedIn => token is not null;
    // OpenSubtitles asks every application to name itself and its version.
    public static string UserAgent => "BlackPearl v" + (typeof(OpenSubtitlesClient).Assembly.GetName().Version is { } version ? $"{version.Major}.{version.Minor}.{version.Build}" : "0");

    // OpenSubtitles' languages: two-letter codes, with Portuguese and Chinese split by region.
    public static IEnumerable<string> ProviderLanguages(string language) => language switch
    {
        "pt" => ["pt-pt", "pt-br"],
        "zh" => ["zh-cn", "zh-tw"],
        _ => [language.ToLowerInvariant()]
    };

    /// <summary>Finds subtitles for the video, in the given languages, best first.</summary>
    public async Task<IReadOnlyList<OnlineSubtitle>> SearchAsync(SubtitleSearch search, CancellationToken ct)
    {
        RequireKey();
        var languages = search.Languages.Where(language => language != "off").Distinct().ToArray();
        var common = new Dictionary<string, string>();
        if (languages.Length > 0) common["languages"] = string.Join(',', languages.SelectMany(ProviderLanguages).Order(StringComparer.Ordinal));
        // Reading the file's ends can wait on a sleeping drive, so it happens off the caller's thread.
        if (search.FilePath is { } file && await Task.Run(() => OnlineSubtitles.MovieHash(file), ct) is { } hash) common["moviehash"] = hash;
        var results = new List<OnlineSubtitle>();
        var custom = !string.IsNullOrWhiteSpace(search.Query);
        // By identity first; a title the provider doesn't know by id is then looked up by name.
        if (!custom && Identity(search) is { } identity)
            results.AddRange(await PageAsync(common.Concat(identity).ToDictionary(), ct));
        if (results.Count == 0)
        {
            var named = new Dictionary<string, string>(common) { ["query"] = (custom ? search.Query! : search.Title).Trim() };
            // Typed text names an episode as "S01E05" and a year as "(2021)", as the search box starts out; OpenSubtitles
            // only finds them as separate fields.
            if (custom && Regex.Match(named["query"], @"(?i)(?<![\p{L}\p{N}])S(\d{1,3})\s*E(\d{1,4})(?![\p{L}\p{N}])") is { Success: true } code)
            {
                named["query"] = named["query"].Remove(code.Index, code.Length).Trim();
                named["type"] = "episode";
                named["season_number"] = int.Parse(code.Groups[1].Value, CultureInfo.InvariantCulture).ToString(CultureInfo.InvariantCulture);
                named["episode_number"] = int.Parse(code.Groups[2].Value, CultureInfo.InvariantCulture).ToString(CultureInfo.InvariantCulture);
            }
            else if (custom && Regex.Match(named["query"], @"\((\d{4})\)\s*$") is { Success: true } year)
            {
                named["query"] = named["query"].Remove(year.Index).Trim();
                named["year"] = year.Groups[1].Value;
            }
            if (named["query"].Length == 0) named.Remove("query");
            if (!custom && search.IsEpisode)
            {
                named["type"] = "episode";
                if (search.Season is { } season) named["season_number"] = season.ToString(CultureInfo.InvariantCulture);
                if (search.Episode is { } episode) named["episode_number"] = episode.ToString(CultureInfo.InvariantCulture);
            }
            else if (!custom) { named["type"] = "movie"; if (search.Year is { } year) named["year"] = year.ToString(CultureInfo.InvariantCulture); }
            results.AddRange(await PageAsync(named, ct));
        }
        return OnlineSubtitles.Rank(results, languages, search.FilePath);
    }
    private static Dictionary<string, string>? Identity(SubtitleSearch search)
    {
        var imdb = search.ImdbId is { } value && Regex.Match(value, @"\A(?:tt)?0*(\d{1,10})\z", RegexOptions.IgnoreCase) is { Success: true } match ? match.Groups[1].Value : null;
        var tmdb = search.TmdbId is { } id && Regex.IsMatch(id, @"\A\d{1,10}\z") ? id.TrimStart('0') : null;
        if (tmdb is null && imdb is null) return null;
        if (search.IsEpisode)
        {
            var ids = new Dictionary<string, string> { ["type"] = "episode" };
            if (tmdb is not null) ids["parent_tmdb_id"] = tmdb; else ids["parent_imdb_id"] = imdb!;
            if (search.Season is { } season) ids["season_number"] = season.ToString(CultureInfo.InvariantCulture);
            if (search.Episode is { } episode) ids["episode_number"] = episode.ToString(CultureInfo.InvariantCulture);
            return ids;
        }
        return tmdb is not null ? new() { ["tmdb_id"] = tmdb, ["type"] = "movie" } : new() { ["imdb_id"] = imdb!, ["type"] = "movie" };
    }
    // OpenSubtitles redirects a search whose parameters aren't sorted and lower case, so they are sent that way.
    internal static string SearchPath(IReadOnlyDictionary<string, string> parameters) =>
        "subtitles?" + string.Join('&', parameters.OrderBy(entry => entry.Key, StringComparer.Ordinal)
            .Select(entry => entry.Key + "=" + Uri.EscapeDataString(entry.Value.ToLowerInvariant()).Replace("%20", "+")));
    private async Task<List<OnlineSubtitle>> PageAsync(IReadOnlyDictionary<string, string> parameters, CancellationToken ct)
    {
        using var response = await SendAsync(() => new HttpRequestMessage(HttpMethod.Get, new Uri(address, SearchPath(parameters))), ct);
        var body = await Body(response, ct);
        return Parse(body).ToList();
    }
    internal static IEnumerable<OnlineSubtitle> Parse(JsonObject body)
    {
        foreach (var entry in body["data"] as JsonArray ?? [])
        {
            if (entry?["attributes"] is not JsonObject attributes || attributes["files"] as JsonArray is not { Count: > 0 } files) continue;
            // A film split over several discs needs every part; BlackPearl plays one file, so only single files are offered.
            if (files.Count > 1) continue;
            var file = files[0]?["file_id"]?.ToString();
            var variant = attributes["language"].Text();
            if (file is null || variant is null || TrackLanguages.Normalize(variant) is not { } language) continue;
            var feature = attributes["feature_details"] as JsonObject;
            var release = attributes["release"].Text() is { Length: > 0 } named ? named : files[0]?["file_name"].Text() ?? "";
            yield return new OnlineSubtitle(OpenSubtitlesClient.Provider, attributes["subtitle_id"]?.ToString() ?? entry["id"]?.ToString() ?? file, file, language,
                Variant(variant), release.Trim(), Number(attributes["download_count"]),
                Flag(attributes["hearing_impaired"]), Flag(attributes["foreign_parts_only"]), Flag(attributes["moviehash_match"]), Flag(attributes["from_trusted"]),
                Flag(attributes["machine_translated"]) || Flag(attributes["ai_translated"]),
                attributes["fps"] is JsonValue fps && fps.TryGetValue<double>(out var rate) && rate > 0 ? rate : null,
                attributes["uploader"]?["name"].Text(),
                feature?["title"].Text() is { } title ? Feature(feature, title) : null,
                DateTimeOffset.TryParse(attributes["upload_date"].Text(), CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var uploaded) ? uploaded : null);
        }
        static bool Flag(JsonNode? node) => node is JsonValue value && value.TryGetValue<bool>(out var flag) && flag;
        static int Number(JsonNode? node) => node is JsonValue value && value.TryGetValue<int>(out var number) ? number : 0;
        // "pt-br" names a file "pt-BR", as Windows and other players write regions.
        static string Variant(string code) => code.Split('-') is [var language, var region] ? language.ToLowerInvariant() + "-" + region.ToUpperInvariant() : code.ToLowerInvariant();
        static string Feature(JsonObject feature, string title) =>
            feature["parent_title"].Text() is { Length: > 0 } show && feature["season_number"] is JsonValue s && s.TryGetValue<int>(out var season) && feature["episode_number"] is JsonValue e && e.TryGetValue<int>(out var episode)
                ? $"{show} S{season:00}E{episode:00}" : feature["year"] is JsonValue y && y.TryGetValue<int>(out var year) && year > 0 ? $"{title} ({year})" : title;
    }

    /// <summary>Signs in with the account, if one is set, and reports its daily allowance.</summary>
    public async Task<OpenSubtitlesAccount?> SignInAsync(CancellationToken ct)
    {
        if (user is null || password is null) return null;
        RequireKey();
        token = null; address = DefaultAddress;
        using var response = await SendAsync(() => new HttpRequestMessage(HttpMethod.Post, new Uri(address, "login"))
            { Content = JsonContent.Create(new { username = user, password }) }, ct, signingIn: true);
        var body = await Body(response, ct);
        token = body["token"].Text() ?? throw new OnlineSubtitlesException("OpenSubtitles didn't sign you in. Try again later.", signIn: true);
        // Each account is served from its own address, such as VIP members' faster one.
        if (body["base_url"].Text() is { Length: > 0 } host && Uri.CheckHostName(host) == UriHostNameType.Dns &&
            (host.Equals("opensubtitles.com", StringComparison.OrdinalIgnoreCase) || host.EndsWith(".opensubtitles.com", StringComparison.OrdinalIgnoreCase)))
            address = new Uri($"https://{host}/api/v1/");
        var account = body["user"] as JsonObject;
        int? remaining = null;
        try
        {
            using var info = await SendAsync(() => new HttpRequestMessage(HttpMethod.Get, new Uri(address, "infos/user")), ct);
            var data = (await Body(info, ct))["data"];
            if (data?["remaining_downloads"] is JsonValue value && value.TryGetValue<int>(out var left)) remaining = left;
        }
        catch (OnlineSubtitlesException) { }
        return new OpenSubtitlesAccount(user, account?["allowed_downloads"] is JsonValue allowed && allowed.TryGetValue<int>(out var count) ? count : 0, remaining,
            account?["level"].Text() ?? "");
    }

    /// <summary>Downloads a subtitle file. Each download counts against the day's allowance.</summary>
    public async Task<SubtitleDownload> DownloadAsync(OnlineSubtitle subtitle, CancellationToken ct)
    {
        RequireKey();
        if (token is null && user is not null) await SignInAsync(ct);
        if (!long.TryParse(subtitle.FileId, NumberStyles.None, CultureInfo.InvariantCulture, out var file)) throw new ArgumentException("Not an OpenSubtitles file.", nameof(subtitle));
        using var response = await SendAsync(() => new HttpRequestMessage(HttpMethod.Post, new Uri(address, "download")) { Content = JsonContent.Create(new { file_id = file }) }, ct);
        var body = await Body(response, ct);
        if (body["link"].Text() is not { } link || !Uri.TryCreate(link, UriKind.Absolute, out var source) || source.Scheme != Uri.UriSchemeHttps)
            throw new OnlineSubtitlesException(Message(body) ?? "OpenSubtitles didn't offer this file. Try another one.");
        // The file itself comes from OpenSubtitles' file servers, without the API's headers.
        using var request = new HttpRequestMessage(HttpMethod.Get, source);
        request.Headers.UserAgent.ParseAdd(UserAgent);
        using var fileResponse = await Reach(() => http.SendAsync(request, HttpCompletionOption.ResponseHeadersRead, ct));
        if (!fileResponse.IsSuccessStatusCode) throw new OnlineSubtitlesException($"OpenSubtitles couldn't send the file ({(int)fileResponse.StatusCode}). Try again later.");
        byte[] content;
        try { content = await ReadLimited(fileResponse.Content, 16 << 20, ct); }
        catch (Exception ex) when (ex is HttpRequestException or IOException) { throw new OnlineSubtitlesException("The download was interrupted. Try again."); }
        return new SubtitleDownload(content, body["file_name"].Text() ?? "subtitles.srt",
            body["remaining"] is JsonValue remaining && remaining.TryGetValue<int>(out var left) ? left : null, body["reset_time"].Text());
    }

    // An answer that isn't the JSON OpenSubtitles sends, such as a proxy's error page, or one cut off, is reported as such.
    private static async Task<JsonObject> Body(HttpResponseMessage response, CancellationToken ct)
    {
        try { return await response.Content.ReadFromJsonAsync<JsonObject>(Json, ct) ?? []; }
        catch (Exception ex) when (ex is JsonException or HttpRequestException or IOException or NotSupportedException or InvalidOperationException)
        { throw new OnlineSubtitlesException("OpenSubtitles sent an answer BlackPearl couldn't read. Try again later."); }
    }
    private void RequireKey()
    {
        if (key is null) throw new OnlineSubtitlesException("This build of BlackPearl has no OpenSubtitles key. Add your own in Settings › Playback › Online subtitles.");
    }
    private static async Task<byte[]> ReadLimited(HttpContent content, int limit, CancellationToken ct)
    {
        await using var stream = await content.ReadAsStreamAsync(ct);
        using var buffer = new MemoryStream();
        var chunk = new byte[81920];
        for (int read; (read = await stream.ReadAsync(chunk, ct)) > 0;)
        {
            if (buffer.Length + read > limit) throw new OnlineSubtitlesException("The subtitle file is too large.");
            buffer.Write(chunk, 0, read);
        }
        return buffer.ToArray();
    }
    private static async Task<HttpResponseMessage> Reach(Func<Task<HttpResponseMessage>> send)
    {
        try { return await send(); }
        catch (HttpRequestException) { throw new OnlineSubtitlesException("OpenSubtitles.com could not be reached. Check your connection and try again."); }
        catch (TaskCanceledException ex) when (ex.InnerException is TimeoutException) { throw new OnlineSubtitlesException("OpenSubtitles.com took too long to answer. Try again."); }
    }
    // Sends an API request, waiting once when OpenSubtitles asks for a pause between requests.
    private async Task<HttpResponseMessage> SendAsync(Func<HttpRequestMessage> create, CancellationToken ct, bool signingIn = false)
    {
        for (var attempt = 0; ; attempt++)
        {
            var request = create();
            request.Headers.UserAgent.ParseAdd(UserAgent);
            request.Headers.Accept.Add(new MediaTypeWithQualityHeaderValue("application/json"));
            if (key is not null) request.Headers.Add("Api-Key", key);
            if (token is not null) request.Headers.Authorization = new AuthenticationHeaderValue("Bearer", token);
            var response = await Reach(() => http.SendAsync(request, ct));
            request.Dispose();
            if (response.IsSuccessStatusCode) return response;
            using (response)
            {
                var text = await response.Content.ReadAsStringAsync(ct);
                JsonObject? body = null;
                try { body = JsonNode.Parse(text) as JsonObject; } catch (JsonException) { }
                if (response.StatusCode == HttpStatusCode.TooManyRequests && attempt == 0)
                {
                    var wait = response.Headers.RetryAfter?.Delta ?? TimeSpan.FromSeconds(1);
                    if (wait <= TimeSpan.FromSeconds(5)) { await Task.Delay(wait, ct); continue; }
                }
                // A sign-in that ran out is renewed once.
                if (response.StatusCode == HttpStatusCode.Unauthorized && token is not null && !signingIn && attempt == 0 && user is not null)
                {
                    token = null; address = DefaultAddress; await SignInAsync(ct); continue;
                }
                throw response.StatusCode switch
                {
                    HttpStatusCode.Unauthorized when signingIn => new OnlineSubtitlesException("OpenSubtitles didn't accept that username and password.", signIn: true),
                    HttpStatusCode.NotAcceptable => new OnlineSubtitlesException(Message(body) is { } quota
                        ? "You've used today's OpenSubtitles downloads. " + Renewal(body!, quota)
                        : "You've used today's OpenSubtitles downloads. Sign in to an OpenSubtitles.com account in Settings for more.", quota: true),
                    HttpStatusCode.Forbidden or HttpStatusCode.Unauthorized => new OnlineSubtitlesException("OpenSubtitles didn't accept BlackPearl's key" +
                        (Message(body) is { } reason ? ": " + reason.TrimEnd('.') + "." : ".")),
                    HttpStatusCode.TooManyRequests => new OnlineSubtitlesException("OpenSubtitles is busy. Wait a moment and try again."),
                    _ => new OnlineSubtitlesException($"OpenSubtitles couldn't answer ({(int)response.StatusCode}). Try again later.")
                };
            }
        }
    }
    private static string? Message(JsonObject? body) => body?["message"].Text() is { Length: > 0 } message ? message.Trim()
        : (body?["errors"] as JsonArray)?.FirstOrDefault().Text() is { Length: > 0 } error ? error.Trim() : null;
    private static string Renewal(JsonObject body, string message) =>
        body["reset_time"].Text() is { Length: > 0 } reset ? $"They renew in {reset}." : message;

    public void Dispose() { if (ownsHttp) http.Dispose(); }
}
