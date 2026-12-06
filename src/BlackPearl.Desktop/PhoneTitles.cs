using System.Collections.Concurrent;
using System.IO;
using System.Net.Http;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using BlackPearl.Core;

namespace BlackPearl.Desktop;

// What BlackPearl Mobile does with titles this PC doesn't have yet (PHONE-REMOTE.md, "Getting what's missing"). Acquire
// asks the PC's acquisition plugins for a missing episode, season or film, step by step as the PC's own Acquire picker
// does; Add titles looks a show or film up and adds it, as the PC's Add title does. Plugins and lookups run here: a phone
// names a library entry, and never sees the library's folders, a plugin's settings or what the PC saved for a title.
// Only the window serves this; the phone host has no plugins loaded. Requests run on the dispatcher thread.
internal sealed class PhoneTitles(LibraryStore library, PhoneLibrary phoneLibrary, Func<PhoneRemoteHost?> current, Action<Action> post, CancellationToken lifetime)
{
    public static readonly string[] Features = ["acquire", "add-title"];
    private static readonly string[] Types = ["acquire-options", "acquire-browse", "acquire-start", "title-search", "title-details", "title-add"];

    public required Func<IReadOnlyList<MediaItem>> Items { get; init; }
    public required Func<IReadOnlyList<LibraryFolder>> Folders { get; init; }
    // The plugins phones may use: none while the window shows someone else's library.
    public required Func<IReadOnlyList<AcquisitionPlugin>> Plugins { get; init; }
    // The options the PC's picker would start a plugin with for this request: those Remember saved, or the plugin's own.
    public Func<AcquisitionPlugin, AcquisitionRequest, AcquisitionOptions?> Saved { get; init; } = (_, _) => null;
    // A plugin's read-only search or list of releases.
    public Func<AcquisitionPlugin, AcquisitionRequest, CancellationToken, Task<AcquisitionResult>> Browse { get; init; } = ContentAcquisition.RunAsync;
    // A download, run as the PC's own Acquire runs one: it shows on the PC as well, and a scan follows.
    public required Func<AcquisitionPlugin, AcquisitionRequest, Task<AcquisitionResult>> Acquire { get; init; }
    public required Func<string, CancellationToken, Task<MetadataSearchResult>> Search { get; init; }
    public required Func<MetadataMatch, CancellationToken, Task<(MetadataMatch Details, MetadataSeason[] Seasons)>> Details { get; init; }
    // A provider poster saved on this PC, for the picture phones ask for.
    public required Func<MetadataMatch, CancellationToken, Task<string?>> Poster { get; init; }
    // Adds the title as the PC's Add title does, and gives the library item that now stands for it: the wanted show's or
    // film's, or the file the library already had. Null when it couldn't be added.
    public required Func<AddTitleChoice, Task<MediaItem?>> Add { get; init; }
    // Completes once the window's library has loaded, as PhoneLibrary.Ready.
    public Task? Ready { get; init; }
    internal TimeSpan ReadyWait { get; set; } = TimeSpan.FromSeconds(15);

    public void Attach(PhoneRemoteHost remote)
    {
        remote.Request += (session, type, message) => { if (Types.Contains(type)) post(() => { if (current() == remote) _ = Run(remote, session, type, message); }); };
        remote.Disconnected += session => { foreach (var key in latest.Keys.Where(key => key.StartsWith(session.PhoneId + "/", StringComparison.Ordinal))) Replaced(key); };
        phoneLibrary.OtherArtwork = PosterPath;
    }

    private static string? Text(JsonElement message, string name) =>
        message.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.String ? value.GetString() : null;
    private static long? Number(JsonElement message, string name) =>
        message.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.Number && value.TryGetInt64(out var number) ? number : null;
    private static bool Flag(JsonElement message, string name) => message.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.True;
    private static string Limit(string? text, int length) => text is null ? "" : text.Length <= length ? text : text[..length];
    private static bool Upcoming(string? date) => DateOnly.TryParse(date, out var day) && day > DateOnly.FromDateTime(DateTime.UtcNow);

    // A phone's newer search or list replaces its older one, as typing into the PC's picker does: the older one's
    // plugin is stopped. By phone and kind (acquire, title).
    private readonly ConcurrentDictionary<string, CancellationTokenSource> latest = new();
    private CancellationTokenSource Latest(PhoneRemoteSession session, string kind)
    {
        var key = session.PhoneId + "/" + kind;
        Replaced(key);
        return latest[key] = CancellationTokenSource.CreateLinkedTokenSource(lifetime);
    }
    private void Replaced(string key)
    {
        if (!latest.TryRemove(key, out var earlier)) return;
        try { earlier.Cancel(); } catch (ObjectDisposedException) { }
    }
    private void Done(PhoneRemoteSession session, string kind, CancellationTokenSource source)
    {
        latest.TryRemove(KeyValuePair.Create(session.PhoneId + "/" + kind, source));
        source.Dispose();
    }

    private async Task Run(PhoneRemoteHost remote, PhoneRemoteSession session, string type, JsonElement message)
    {
        var number = Number(message, "request") ?? 0;
        void Fail(string code, string text) => remote.SendMessage(session, new { type = "error", code, message = text, request = number });
        try
        {
            if (Ready is { IsCompleted: false } ready)
            {
                await Task.WhenAny(ready, Task.Delay(ReadyWait, lifetime));
                if (current() != remote) return;
                if (!ready.IsCompleted) { Fail("loading", "BlackPearl on the PC is still loading its library. Try again in a moment."); return; }
            }
            switch (type)
            {
                case "acquire-options": AcquireOptions(remote, session, number, message, Fail); break;
                case "acquire-browse": await AcquireBrowse(remote, session, number, message, Fail); break;
                case "acquire-start": await AcquireStart(remote, session, number, message, Fail); break;
                case "title-search": await TitleSearch(remote, session, number, message, Fail); break;
                case "title-details": await TitleDetails(remote, session, number, message, Fail); break;
                case "title-add": await TitleAdd(remote, session, number, message, Fail); break;
            }
        }
        // A newer request of the phone's replaced this one, or its link closed. A phone still waiting hears why.
        catch (OperationCanceledException) when (!lifetime.IsCancellationRequested)
        {
            try { Fail("replaced", "The phone asked for something else."); } catch (Exception) { }
        }
        catch (Exception ex) when (!lifetime.IsCancellationRequested)
        {
            PlaybackDiagnostics.Record("phone-titles-failed", new { type, error = ex.GetType().Name });
            // Not the exception's own message: those can name folders or addresses, which phones never see.
            try { Fail("failed", ex is HttpRequestException ? "The PC couldn't reach the title's provider. Check its internet connection." : "The PC couldn't do that. Try again."); }
            catch (Exception) { }
        }
    }

    // ---- Acquire ----

    // What Acquire is for, worked out here from the library, as the PC's own Acquire works it out from a card: a missing
    // or upcoming episode, the missing and upcoming episodes of a season, or a film added without its file.
    private AcquisitionRequest? Target(JsonElement message, out string problem)
    {
        var all = Items(); var folders = Folders();
        var id = Text(message, "id"); var level = Text(message, "level"); var season = Number(message, "season");
        var item = id is null ? null : all.FirstOrDefault(x => x.Id == id);
        problem = "";
        if (item is null) { problem = "That title is no longer in the library on the PC."; return null; }
        var request = level switch
        {
            "episode" when item.IsVirtual => ContentAcquisition.ForEpisode(item, all, folders),
            "season" when season is >= 0 and < 10000 => ContentAcquisition.ForSeason(item, (int)season, all, folders),
            "movie" when item.IsVirtual && item.Series is null => ContentAcquisition.ForMovie(item, folders),
            _ => null,
        };
        if (request is not null) return request;
        problem = level is "episode" or "movie" && !item.IsVirtual ? "It's on the PC already."
            : level == "season" && !all.Any(x => x.IsVirtual && x.Season == season && x.Episode is not null && LibraryIdentity.SameShow(x, item)) ? "Nothing in this season is missing any more."
            : level is not ("episode" or "season" or "movie") ? "The phone asked for something the PC can't acquire."
            : "The PC has no library folder to put it in. Add one in Settings › Library on the PC.";
        return null;
    }
    private AcquisitionPlugin[] PluginsFor(AcquisitionRequest request) => Plugins().Where(x => x.Supports(request.ContentType)).ToArray();

    // The release options a phone sends, checked as the PC's picker checks its own fields.
    private static AcquisitionOptions? Options(JsonElement message)
    {
        if (!message.TryGetProperty("options", out var options) || options.ValueKind != JsonValueKind.Object) return null;
        var bad = false;
        string? Field(string name, int length)
        {
            if (!options.TryGetProperty(name, out var value) || value.ValueKind != JsonValueKind.String) return null;
            var text = value.GetString()!.Trim();
            if (text.Length > length) bad = true;
            return text;
        }
        int? Whole(string name)
        {
            if (!options.TryGetProperty(name, out var value) || value.ValueKind != JsonValueKind.Number) return null;
            if (value.TryGetInt32(out var whole) && whole is > -100000 and < 100000) return whole;
            bad = true;
            return null;
        }
        var result = new AcquisitionOptions(Field("query", 200), Field("sourceUrl", 2000) is { Length: > 0 } source ? source : null, Whole("resolution"),
            Field("filter", 500) ?? "", Whole("episodeOffset"), Whole("providerSeason"));
        return bad || result.Resolution is not (null or 0 or 480 or 720 or 1080 or 2160) ? null : result;
    }

    // The request, the plugins that get its kind, the one the PC used last for it, and each one's starting options.
    private void AcquireOptions(PhoneRemoteHost remote, PhoneRemoteSession session, long number, JsonElement message, Action<string, string> fail)
    {
        if (Target(message, out var problem) is not { } request) { fail("nothing-to-acquire", problem); return; }
        var plugins = PluginsFor(request);
        var last = library.Setting(ContentAcquisition.ProviderKey(request));
        var reply = new
        {
            type = "acquire-options", request = number, name = request.Name, scope = request.Scope, title = request.Title, year = request.Year, season = request.Season,
            contentType = request.ContentType,
            episodes = request.Episodes.Take(400).Select(x => new { x.Season, x.Episode, Title = Limit(x.Title, 80), x.AirDate, x.Upcoming }).ToArray(),
            episodeCount = request.Episodes.Length,
            plugins = plugins.Select(plugin => new
            {
                plugin.Id, plugin.Name, Description = Limit(plugin.Description, 200), plugin.Interactive, plugin.TimeoutSeconds,
                Options = Saved(plugin, request) ?? new AcquisitionOptions(Query: request.Title),
            }).ToArray(),
            plugin = plugins.FirstOrDefault(x => x.Id == last)?.Id ?? plugins.FirstOrDefault(x => x.Interactive)?.Id ?? plugins.FirstOrDefault()?.Id,
        };
        remote.SendMessage(session, Encoding.UTF8.GetByteCount(Wire.Serialize(reply)) < 60000 ? reply : reply with { episodes = reply.episodes.Take(40).ToArray() });
    }

    private (AcquisitionPlugin Plugin, AcquisitionRequest Request)? PluginAndTarget(JsonElement message, Action<string, string> fail)
    {
        if (Target(message, out var problem) is not { } request) { fail("nothing-to-acquire", problem); return null; }
        var id = Text(message, "plugin");
        if (PluginsFor(request).FirstOrDefault(x => x.Id == id) is not { } plugin) { fail("no-plugin", "That plugin isn't on the PC any more. Choose another."); return null; }
        return (plugin, request);
    }

    // Release ids are the plugin's own and can be a magnet link of a kilobyte or more each: a season's list didn't fit in
    // a message. Phones get short ones for the last list each was sent, which Download turns back into the plugin's.
    // They stand for the releases of one plugin's list for one request: Download for another plugin or title is stale.
    private readonly ConcurrentDictionary<string, (string Plugin, string Request, Dictionary<string, string> Ids)> releaseIds = new();

    // A plugin's titles or releases, ranked and with the best of each ticked as the PC's picker does them.
    private async Task AcquireBrowse(PhoneRemoteHost remote, PhoneRemoteSession session, long number, JsonElement message, Action<string, string> fail)
    {
        if (PluginAndTarget(message, fail) is not ({ } plugin, { } request)) return;
        if (!plugin.Interactive) { fail("not-interactive", $"{plugin.Name} doesn't list releases. Download sends it the request."); return; }
        var action = Text(message, "action");
        if (action is not ("search" or "releases")) { fail("protocol", "Unknown acquire action."); return; }
        if (Options(message) is not { } options) { fail("options", "Check the search title, filter and episode offset."); return; }
        if (string.IsNullOrWhiteSpace(options.Query)) { fail("options", "Enter a title to search for."); return; }
        if (action == "search") options = options with { SourceUrl = null };
        var source = Latest(session, "acquire");
        AcquisitionResult result;
        var replaced = false;
        try { result = await Browse(plugin, request with { Action = action, Options = options, SelectedReleases = null }, source.Token); }
        finally { replaced = source.IsCancellationRequested; Done(session, "acquire", source); }
        // A newer list the phone asked for replaced this one, though the plugin had finished: that one answers instead.
        if (replaced) throw new OperationCanceledException();
        if (current() != remote) return;
        var shows = result.Stage == "shows";
        var fresh = result.Success && result.Stage is "shows" or "releases";
        var choices = !fresh ? [] : shows ? result.Choices ?? [] : ContentAcquisition.RankChoices(result.Choices ?? [], options.Query, ContentAcquisition.ExistingNames(request, Items()));
        var picks = fresh && !shows ? choices.Where(x => x.Matches).GroupBy(x => x.Episode).Select(x => x.First().Id).ToArray() : [];
        var best = fresh && shows ? ContentAcquisition.BestTitle(choices, [request.Title, request.OriginalTitle, options.Query], request.Year)?.Id : null;
        // A title's id is what the phone sends back as its provider page, so titles keep theirs.
        if (fresh && !shows)
        {
            var full = choices.Select(x => x.Id).ToArray();
            var shortIds = choices.Select((_, index) => "r" + index).ToArray();
            releaseIds[session.PhoneId] = (plugin.Id, request.Scope + "/" + request.Name, shortIds.Zip(full).ToDictionary(x => x.First, x => x.Second));
            var byFull = full.Zip(shortIds).GroupBy(x => x.First).ToDictionary(x => x.Key, x => x.First().Second);
            choices = choices.Select((x, index) => x with { Id = shortIds[index] }).ToArray();
            picks = picks.Select(id => byFull[id]).ToArray();
        }
        // Each message is at most 64 KiB: the list loses releases from its end, which ranking put last.
        for (var count = Math.Min(choices.Length, 300); ; count -= Math.Max(1, count / 8))
        {
            var listed = choices.Take(count).Select(x => new
            {
                x.Id, Title = Limit(x.Title, 300), Detail = Limit(x.Detail, 200), x.Matches, x.Episode, Code = x.EpisodeCode, x.Resolution,
                SuggestedFilter = Limit(x.SuggestedFilter, 300), x.Assignable,
            }).ToArray();
            var reply = new
            {
                type = "acquire-results", request = number, success = result.Success, message = Limit(result.Message, 400), stage = fresh ? result.Stage : null,
                choices = listed, total = choices.Length, picks = picks.Where(id => listed.Any(x => x.Id == id)).ToArray(), best = listed.Any(x => x.Id == best) ? best : null,
            };
            if (count == 0 || Encoding.UTF8.GetByteCount(Wire.Serialize(reply)) < 60000) { remote.SendMessage(session, reply); return; }
        }
    }

    // Downloads the releases the phone ticked, or hands a plugin without a picker the request, as the PC's Download does.
    private async Task AcquireStart(PhoneRemoteHost remote, PhoneRemoteSession session, long number, JsonElement message, Action<string, string> fail)
    {
        if (PluginAndTarget(message, fail) is not ({ } plugin, { } request)) return;
        if (plugin.Interactive)
        {
            if (Options(message) is not { } options) { fail("options", "Check the search title, filter and episode offset."); return; }
            var selected = message.TryGetProperty("selected", out var list) && list.ValueKind == JsonValueKind.Array
                ? list.EnumerateArray().Where(x => x.ValueKind == JsonValueKind.String).Select(x => x.GetString()!).Where(x => x.Length is > 0 and <= 8192).Distinct().Take(500).ToArray() : [];
            if (selected.Length == 0) { fail("nothing-selected", "Tick a release to download."); return; }
            var known = releaseIds.TryGetValue(session.PhoneId, out var listed) && listed.Plugin == plugin.Id && listed.Request == request.Scope + "/" + request.Name ? listed.Ids : null;
            if (known is null || selected.Any(id => !known.ContainsKey(id))) { fail("stale", "The releases changed since they were listed. Load them again."); return; }
            selected = selected.Select(id => known[id]).Distinct().ToArray();
            // Remember saves what the PC's picker saves: the plugin's options for this title's season, and the plugin.
            if (Flag(message, "remember"))
            {
                library.Setting(ContentAcquisition.PreferenceKey(plugin.Id, request), Wire.Serialize(options));
                library.Setting(ContentAcquisition.ProviderKey(request), plugin.Id);
            }
            request = request with { Action = "acquire", Options = options, SelectedReleases = selected };
        }
        var result = await Acquire(plugin, request);
        if (current() != remote) return;
        remote.SendMessage(session, new { type = "acquire-done", request = number, success = result.Success, message = Limit(result.Message, 400) });
    }

    // ---- Add titles ----

    // The provider results a phone was shown, by the key it names them with, and what their details said once asked.
    private readonly ConcurrentDictionary<string, MetadataMatch> matches = new();
    private readonly ConcurrentDictionary<string, (MetadataMatch Details, MetadataSeason[] Seasons)> details = new();
    // Poster tokens, as the library's pictures have, standing for a result's provider poster.
    private readonly ConcurrentDictionary<string, string> posters = new();
    private static string Key(MetadataMatch match) => $"{match.Provider}:{match.Type}:{match.Id}";
    private string Remember(MetadataMatch match)
    {
        if (matches.Count > 600) { matches.Clear(); details.Clear(); posters.Clear(); }
        var key = Key(match);
        matches[key] = match;
        return key;
    }
    private string? PosterToken(string key, MetadataMatch match)
    {
        if (match.Poster is null) return null;
        var token = "p" + Convert.ToHexString(SHA256.HashData(Encoding.UTF8.GetBytes(key)))[..23].ToLowerInvariant();
        posters[token] = key;
        return token;
    }
    private async Task<string?> PosterPath(string token, CancellationToken ct)
    {
        if (!posters.TryGetValue(token, out var key) || !matches.TryGetValue(key, out var match)) return null;
        try { return await Poster(match, ct); }
        catch (Exception ex) when (ex is HttpRequestException or IOException or InvalidOperationException or ArgumentException) { return null; }
    }
    private static string KindName(MetadataMatch match) => match.Kind == "Anime" ? "Anime" : match.Type == "tv" ? "Show" : "Movie";
    // The library's entries for titles it has already, one per match (null for the others), worked out together.
    private async Task<PhoneLibrary.Entry?[]> InLibrary(IReadOnlyList<MetadataMatch> found)
    {
        var all = Items();
        return await phoneLibrary.TitleEntries(found.Select(match => AddTitleDialog.Existing(match, all)).ToArray());
    }

    // Looks a title up as the PC's Add title does: films from every provider, shows from those with episode lists.
    private async Task TitleSearch(PhoneRemoteHost remote, PhoneRemoteSession session, long number, JsonElement message, Action<string, string> fail)
    {
        var query = Text(message, "query")?.Trim() ?? "";
        if (query.Length is < 2 or > 100) { fail("query", "Type at least two letters of the title."); return; }
        var source = Latest(session, "title");
        MetadataSearchResult found;
        try { found = await Search(query, source.Token); }
        finally { Done(session, "title", source); }
        if (current() != remote) return;
        var shown = found.Matches.Where(x => x.Type == "movie" || x.Provider is "tmdb" or "tvmaze").Take(30).ToArray();
        var existing = await InLibrary(shown);
        if (current() != remote) return;
        var results = shown.Select((match, index) =>
        {
            var key = Remember(match);
            return new
            {
                key, title = Limit(match.Title, 180), year = match.Year, kind = KindName(match), type = match.Type, provider = match.Provider, overview = Limit(match.Overview, 300),
                upcoming = match.Type == "movie" && Upcoming(match.ReleaseDate), poster = PosterToken(key, match), existing = existing[index],
            };
        }).ToArray();
        for (var count = results.Length; ; count--)
        {
            var reply = new { type = "title-results", request = number, results = results.Take(count).ToArray(), warnings = found.Warnings.Select(x => Limit(x, 200)).Take(4).ToArray() };
            if (count == 0 || Encoding.UTF8.GetByteCount(Wire.Serialize(reply)) < 60000) { remote.SendMessage(session, reply); return; }
        }
    }

    private async Task<(MetadataMatch Details, MetadataSeason[] Seasons)?> DetailsOf(string? key, CancellationToken ct)
    {
        if (key is null || !matches.TryGetValue(key, out var match)) return null;
        if (details.TryGetValue(key, out var known)) return known;
        var fetched = await Details(match, ct);
        details[key] = fetched;
        // The details' poster is the one the add saves.
        if (fetched.Details.Poster is not null) matches[key] = fetched.Details with { Provider = match.Provider, Type = match.Type, Id = match.Id };
        return fetched;
    }

    // What the Add sheet shows: the title, its kind, and for a show its seasons.
    private async Task TitleDetails(PhoneRemoteHost remote, PhoneRemoteSession session, long number, JsonElement message, Action<string, string> fail)
    {
        var key = Text(message, "key");
        var source = Latest(session, "title");
        (MetadataMatch Details, MetadataSeason[] Seasons)? found;
        try { found = await DetailsOf(key, source.Token); }
        finally { Done(session, "title", source); }
        if (found is not ({ } match, { } seasons)) { fail("gone", "Search for the title again."); return; }
        if (current() != remote) return;
        var existing = (await InLibrary([match]))[0];
        if (current() != remote) return;
        var movie = match.Type == "movie";
        remote.SendMessage(session, new
        {
            type = "title-details", request = number, key, title = Limit(match.Title, 180), year = match.Year, kind = KindName(match),
            provider = match.Provider, overview = Limit(match.Overview, 1200), runtimeMinutes = match.RuntimeMinutes, releaseDate = match.ReleaseDate,
            upcoming = movie && Upcoming(match.ReleaseDate), movie, poster = PosterToken(key!, matches.GetValueOrDefault(key!) ?? match),
            seasons = seasons.Select(WantedTitles.Summary).OrderBy(x => x.Number == 0 ? int.MaxValue : x.Number).Take(200).Select(x => new { x.Number, x.Episodes, x.Aired }).ToArray(),
            existing,
        });
    }

    // Adds the title as the PC's Add title does, and answers the library entry the phone opens.
    private async Task TitleAdd(PhoneRemoteHost remote, PhoneRemoteSession session, long number, JsonElement message, Action<string, string> fail)
    {
        if (await DetailsOf(Text(message, "key"), lifetime) is not ({ } match, { } seasons)) { fail("gone", "Search for the title again."); return; }
        var movie = match.Type == "movie";
        if (AddTitleDialog.Existing(match, Items()) is { } existing)
        {
            var entry = await phoneLibrary.TitleEntry(existing);
            if (current() != remote) return;
            remote.SendMessage(session, new { type = "title-added", request = number, entry, already = true });
            return;
        }
        var kind = Text(message, "kind") is { } chosen && chosen is "Movie" or "Show" or "Anime" ? chosen : KindName(match);
        var tracked = movie ? [] : message.TryGetProperty("seasons", out var list) && list.ValueKind == JsonValueKind.Array
            ? list.EnumerateArray().Where(x => x.ValueKind == JsonValueKind.Number && x.TryGetInt32(out _)).Select(x => x.GetInt32())
                .Where(n => seasons.Any(s => s.Number == n)).Distinct().Order().ToArray() : [];
        if (!movie && seasons.Length == 0) { fail("no-episodes", "This source has no episode list for the show. Choose its TMDB or TVmaze result to track episodes."); return; }
        if (!movie && tracked.Length == 0) { fail("no-seasons", "Choose at least one season to track."); return; }
        var watchedThrough = movie ? 0 : (int)Math.Clamp(Number(message, "watchedThrough") ?? 0, 0, 10000);
        string? poster = null;
        try { poster = await Poster(match, lifetime); }
        catch (Exception ex) when (ex is HttpRequestException or IOException or InvalidOperationException or ArgumentException) { }
        var addNew = !message.TryGetProperty("addNewSeasons", out var add) || add.ValueKind != JsonValueKind.False;
        var item = await Add(new AddTitleChoice(null, match, seasons, kind, tracked, addNew, watchedThrough, movie && Flag(message, "seen"), poster));
        if (current() != remote) return;
        if (item is null) { fail("failed", "The PC couldn't add it. Try again on the PC."); return; }
        var added = await phoneLibrary.TitleEntry(item);
        if (current() != remote) return;
        remote.SendMessage(session, new { type = "title-added", request = number, entry = added, already = false });
    }
}
