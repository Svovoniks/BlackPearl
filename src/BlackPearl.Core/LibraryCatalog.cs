using System.Text.RegularExpressions;

namespace BlackPearl.Core;

// Version names the release an episode card shows when the library holds several files of that episode.
// Status marks a season with no file at all: "Missing", or "Upcoming" when none of its episodes has aired.
public record LibraryCard(string DisplayTitle, string Caption, string? Poster, MediaItem Media, string Level, int? Season = null, string? Version = null, int Versions = 1, string? Status = null);

public static class LibraryCatalog
{
    // The Music library category; 4, 5 and 7 are the Unavailable, Missing and Unmatched views.
    public const int Music = 6, Unmatched = 7;
    // Shows and films with no match yet. Every title starts here and lists under Unmatched rather than Shows, Anime or Movies
    // until something identifies one of its files. Bonus clips are never looked up on their own, so they don't count, and a
    // title someone locked by hand is settled. So is a folder of shorts whose files were each identified as a film of their own.
    public static HashSet<string> UnmatchedTitles(IEnumerable<MediaItem> items) => items
        .Where(x => x.Available && !x.IsVirtual && !x.IsExtra && !x.IsBonus && !x.IsMusic)
        .GroupBy(LibraryIdentity.ShowKey)
        .Where(title => title.All(x => !x.Matched && !x.MetadataLocked && x.MetadataId is null && (x.ProviderIds?.Count ?? 0) == 0 && x.EpisodeSource is null))
        .Select(title => title.Key).ToHashSet();
    public static Task<List<LibraryCard>> SearchAsync(IEnumerable<MediaItem> source, string query, int filter = 0,
        string? series = null, string? kind = null, int? season = null, CancellationToken cancellation = default, bool displaySpecials = false, string? preferVersion = null) => Task.Run(() =>
    {
        var visible = source.Where(item =>
        {
            cancellation.ThrowIfCancellationRequested();
            return filter switch
            {
                1 => item.Kind == "Movie", 2 => item.Kind == "Show", 3 => item.Kind == "Anime", Music => item.IsMusic,
                4 => !File.Exists(item.Poster) && !File.Exists(item.SeriesPoster) && !File.Exists(item.SeasonPoster),
                5 => !item.Available, _ => true
            };
        });
        return Search(visible, query, series, kind, season, cancellation, displaySpecials, preferVersion);
    }, cancellation);
    public static IEnumerable<MediaItem> CardItems(IEnumerable<MediaItem> source, LibraryCard card, bool displaySpecials = false, string? preferVersion = null) =>
        PreferredFiles(card.Level is "series" or "season"
            ? source.Where(x => LibraryIdentity.SameShow(x, card.Media) && (card.Level != "season" || (x.Season ?? -1) == card.Season || displaySpecials && card.Season > 0 && x.Season == 0 && (x.AirsBeforeSeason == card.Season || x.AirsAfterSeason == card.Season)))
            : source.Where(x => x.Id == card.Media.Id), preferVersion)
        .Where(x => !x.IsVirtual).OrderBy(x => displaySpecials && x.Season == 0 ? x.AirsBeforeSeason ?? x.AirsAfterSeason ?? 0 : x.Season ?? int.MaxValue)
        .ThenBy(x => displaySpecials && x.Season == 0 && (x.AirsBeforeSeason is not null || x.AirsAfterSeason is not null)
            ? x.AirsBeforeSeason is not null ? (x.AirsBeforeEpisode ?? 1) - 0.5 : double.MaxValue : x.Episode ?? int.MaxValue).ThenBy(x => x.Path);
    public static List<LibraryCard> Search(IEnumerable<MediaItem> source, string query, string? series = null, string? kind = null, int? season = null, CancellationToken cancellation = default, bool displaySpecials = false, string? preferVersion = null,
        IReadOnlyDictionary<string, string>? versionLabels = null) =>
        Browse(source, series, kind, season, cancellation, displaySpecials, preferVersion, versionLabels).Where(card =>
        {
            cancellation.ThrowIfCancellationRequested();
            return string.IsNullOrWhiteSpace(query) || new[] { card.DisplayTitle, card.Caption, card.Media.Title, card.Media.Path }
                .Any(value => value.Contains(query.Trim(), StringComparison.OrdinalIgnoreCase));
        }).ToList();
    private static string? Existing(IEnumerable<string?> paths, CancellationToken cancellation = default) => paths.FirstOrDefault(p =>
    {
        cancellation.ThrowIfCancellationRequested();
        return ArtworkCache.IsUsable(p);
    });
    // A poster shared from the show or season is not episode art, whatever its recorded source.
    public static string? EpisodeArtwork(MediaItem item, CancellationToken cancellation = default) => Existing(item.PosterSource is null or "Local artwork" &&
        !string.Equals(item.Poster, item.SeriesPoster, StringComparison.OrdinalIgnoreCase) && !string.Equals(item.Poster, item.SeasonPoster, StringComparison.OrdinalIgnoreCase)
        ? [item.Poster, item.EpisodePoster, item.GeneratedEpisodePoster, item.SeasonPoster, item.SeriesPoster]
        : [item.EpisodePoster, item.GeneratedEpisodePoster, item.SeasonPoster, item.SeriesPoster, item.Poster], cancellation);
    // One file per episode. A preferred version name, such as "Color", picks that release wherever an episode has several.
    // versionLabels names the releases of files that have no paths to read them from (EpisodeVersionLabels).
    public static IEnumerable<MediaItem> PreferredFiles(IEnumerable<MediaItem> source, string? preferVersion = null, IReadOnlyDictionary<string, string>? versionLabels = null)
    {
        var all = source as IReadOnlyCollection<MediaItem> ?? source.ToArray();
        var preferred = new HashSet<string>();
        if (!string.IsNullOrWhiteSpace(preferVersion))
            foreach (var group in all.Where(x => !x.IsVirtual && x.Series is not null && x.Season is not null && x.Episode is not null && x.NumberingConflict is null)
                .GroupBy(x => (Show: LibraryIdentity.ShowKey(x), x.Season, x.Episode, x.EpisodeEnd)).Where(g => g.Count() > 1))
            {
                var versions = group.ToArray();
                foreach (var version in versions.Where(v => Label(v, versions, versionLabels).Equals(preferVersion, StringComparison.OrdinalIgnoreCase))) preferred.Add(version.Id);
            }
        var covered = new HashSet<string>();
        foreach (var item in all.OrderBy(x => x.IsVirtual).ThenByDescending(x => x.Available).ThenByDescending(x => preferred.Contains(x.Id))
            .ThenByDescending(x => (x.EpisodeEnd ?? x.Episode) - x.Episode).ThenBy(x => x.Path, StringComparer.OrdinalIgnoreCase))
        {
            // An album has no versions: tracks that share a disc and number are different songs.
            var keys = item.IsMusic || item.Season is null || item.NumberingConflict is not null ? [] :
                LibraryIdentity.EpisodeNumbers(item).Select(n => $"{LibraryIdentity.ShowKey(item)}:{item.Season}:{n}").ToArray();
            if (keys.Length > 0 && keys.All(covered.Contains)) continue;
            foreach (var key in keys) covered.Add(key);
            yield return item;
        }
    }
    public static List<LibraryCard> Browse(IEnumerable<MediaItem> source, string? series = null, string? kind = null, int? season = null, CancellationToken cancellation = default, bool displaySpecials = false, string? preferVersion = null,
        IReadOnlyDictionary<string, string>? versionLabels = null)
    {
        cancellation.ThrowIfCancellationRequested();
        var items = source.Where(item => !item.IsExtra).Select(item => { cancellation.ThrowIfCancellationRequested(); return item; }).ToArray();
        if (series is null)
        {
            // A film's clips show on the film's page, not as cards of their own.
            var filmExtras = items.Where(x => x.ExtraOf is not null).ToLookup(x => x.ExtraOf!);
            // Copies of one film share its card, which leads with the first available copy until a version is chosen.
            return items.Where(x => x.ExtraOf is null).GroupBy(LibraryIdentity.TitleKey, StringComparer.OrdinalIgnoreCase).Select(g =>
            {
                cancellation.ThrowIfCancellationRequested();
                var film = g.First().Series is null;
                var copies = film ? OrderVersions(g) : [];
                var item = film ? copies[0] : g.OrderBy(x => x.IsVirtual).ThenByDescending(x => x.Available).First();
                var seasons = g.Select(x => x.Season).Distinct().Count();
                var clips = film ? copies.Sum(copy => filmExtras[copy.Id].Count()) : 0;
                var status = TitleStatus(g.ToArray());
                if (item.IsMusic) return AlbumCard(g.ToArray(), item, cancellation);
                return new LibraryCard(item.ShownTitle, item.Series is null ? item.Caption + (clips > 0 ? $" · {clips} {(clips == 1 ? "extra" : "extras")}" : "") +
                    (copies.Length > 1 ? $" · {copies.Length} versions" : "") +
                    (item.IsVirtual ? " · " + status + (status == "Upcoming" && DateOnly.TryParse(item.AirDate, out var release) ? " · " + release.ToString("MMM d, yyyy", System.Globalization.CultureInfo.InvariantCulture) : "") : item.Available ? "" : " · Unavailable") :
                    (item.Year is null ? "" : item.Year + " · ") + $"{seasons} {(seasons == 1 ? "season" : "seasons")} · {LibraryIdentity.EpisodeCount(g)} episodes" +
                    (g.Any(x => x.IsVirtual) ? $" · {g.Count(x => x.IsVirtual)} missing/upcoming" : "") + (g.Any(x => x.Available) || g.All(x => x.IsVirtual) ? "" : " · Unavailable"),
                    Existing(film ? copies.Select(x => x.Poster).Concat(copies.Select(x => x.SeriesPoster)) : g.Select(x => x.SeriesPoster).Concat(g.Select(x => x.Poster)).Concat(g.Select(x => x.SeasonPoster)), cancellation),
                    item, item.Series is null ? "movie" : "series", Versions: Math.Max(1, copies.Length), Status: status);
            }).OrderBy(x => x.DisplayTitle).ToList();
        }
        var episodes = items.Where(x => LibraryIdentity.InShow(x, series, kind));
        // An album lists its tracks straight away, disc by disc.
        if (kind == MusicFiles.Kind || episodes.Any() && episodes.All(x => x.IsMusic))
        {
            var discs = episodes.Select(e => e.Season).Distinct().Count();
            return episodes.OrderBy(x => x.Season ?? int.MaxValue).ThenBy(x => x.Episode ?? int.MaxValue).ThenBy(x => x.Path, StringComparer.OrdinalIgnoreCase)
                .Select(x => new LibraryCard(x.EpisodeDisplayTitle, string.Join(" · ", new[] { x.Artist, x.DurationSeconds is > 0 ? MusicFiles.Duration(x.DurationSeconds.Value) : null,
                    discs > 1 ? $"Disc {x.Season}" : null, x.Available ? null : "Unavailable" }.Where(t => t is not null)),
                    EpisodeArtwork(x, cancellation), x, "episode", x.Season)).ToList();
        }
        if (season is null)
            // Specials and extras follow the numbered seasons they accompany; a season counts its missing episodes as its show does.
            return episodes.GroupBy(x => x.Season ?? -1).OrderBy(g => g.Key < 0 ? int.MaxValue : g.Key == 0 ? int.MaxValue - 1 : g.Key).Select(g =>
            {
                var status = TitleStatus(g.ToArray());
                return new LibraryCard(SeasonName(g.Key, g),
                    SeasonCaption(g) + (g.Key > 0 && episodes.Count(x => SeasonExtra(x, g.Key)) is > 0 and var clips ? $" · {clips} {(clips == 1 ? "extra" : "extras")}" : "") + (status is null ? "" : " · " + status),
                    Existing(g.Select(x => x.SeasonPoster).Concat(g.Select(x => x.SeriesPoster)).Concat(g.Select(x => x.Poster)), cancellation), g.First(), "season", g.Key, Status: status);
            }).ToList();
        var seasonItems = episodes.Where(x => (x.Season ?? -1) == season || SeasonExtra(x, season) || displaySpecials && season > 0 && x.Season == 0 && (x.AirsBeforeSeason == season || x.AirsAfterSeason == season)).ToArray();
        return PreferredFiles(seasonItems, preferVersion, versionLabels).OrderBy(x => x.Season == 0 && season > 0 ? x.AirsBeforeSeason == season ? (x.AirsBeforeEpisode ?? 1) - 0.5 : double.MaxValue : x.Episode ?? int.MaxValue)
            .ThenBy(x => x.IsBonus ? x.BonusOrder : -1).ThenBy(x => x.Path).Select(x =>
            {
                var versions = Versions(seasonItems, x);
                var version = versions.Length > 1 ? Label(x, versions, versionLabels) : null;
                return new LibraryCard(x.Episode is not null ? x.EpisodeDisplayTitle : x.IsBonus && !string.IsNullOrWhiteSpace(x.EpisodeTitle) ? x.EpisodeTitle : Path.GetFileNameWithoutExtension(x.Path),
                    x.Caption + (x.IsVirtual ? DateOnly.TryParse(x.AirDate, out var date) && date > DateOnly.FromDateTime(DateTime.UtcNow) ? " · Upcoming" : " · Missing" : x.Available ? "" : " · Unavailable") +
                    (version is null ? "" : $" · {version} · {versions.Length} versions"),
                    EpisodeArtwork(x, cancellation), x, "episode", season, version, versions.Length);
            }).ToList();
    }
    private static LibraryCard AlbumCard(MediaItem[] tracks, MediaItem first, CancellationToken cancellation)
    {
        var artists = tracks.Select(x => x.Artist).OfType<string>().Distinct(StringComparer.OrdinalIgnoreCase).Take(2).ToArray();
        var count = tracks.Count(x => !x.IsVirtual);
        var caption = string.Join(" · ", new[] { artists.Length == 1 ? artists[0] : artists.Length > 1 ? "Various artists" : null,
            first.Year?.ToString(), $"{count} {(count == 1 ? "track" : "tracks")}", tracks.Any(x => x.Available) ? null : "Unavailable" }.Where(x => x is not null));
        return new LibraryCard(first.Series!, caption, Existing(tracks.Select(x => x.SeriesPoster).Concat(tracks.Select(x => x.Poster)), cancellation), first, "series");
    }
    // The clips that came with a film, in name order.
    // Clips that came with any copy of the film count for all of them.
    public static MediaItem[] Extras(IEnumerable<MediaItem> source, MediaItem film)
    {
        if (film.Series is not null) return [];
        var all = source as IReadOnlyCollection<MediaItem> ?? source.ToArray();
        var clips = all.Where(x => x.ExtraOf is not null && !x.IsVirtual).ToArray();
        if (clips.Length == 0) return [];
        // Only the films that have clips are compared, rather than finding every copy of this one.
        var owners = clips.Select(x => x.ExtraOf!).ToHashSet();
        var copies = all.Where(x => owners.Contains(x.Id) && (x.Id == film.Id || IsVersionOf(film, x))).Select(x => x.Id).Append(film.Id).ToHashSet();
        return clips.Where(x => copies.Contains(x.ExtraOf!)).OrderBy(x => x.Title, StringComparer.CurrentCultureIgnoreCase).ToArray();
    }
    // A bonus clip from a season's own extras folder also lists at the end of that season.
    public static bool SeasonExtra(MediaItem item, int? season) => season > 0 && item.IsBonus && item.Season == 0 && item.AirsAfterSeason == season;
    // A season holding nothing but bonus clips is the show's extras, not a run of numbered specials.
    public static string SeasonName(int season, IEnumerable<MediaItem>? members = null) => season < 0 ? "Season unknown" :
        season == 0 ? members is not null && members.Any() && members.All(x => x.IsBonus) ? "Extras" : "Specials" : $"Season {season}";
    // A season made only of placeholders is missing as a whole, or upcoming when no episode has aired yet.
    public static string? SeasonStatus(IEnumerable<MediaItem> members)
    {
        var items = members as IReadOnlyCollection<MediaItem> ?? members.ToArray();
        if (items.Count == 0 || !items.All(x => x.IsVirtual)) return null;
        var today = DateOnly.FromDateTime(DateTime.UtcNow);
        return items.All(x => DateOnly.TryParse(x.AirDate, out var date) && date > today) ? "Upcoming" : "Missing";
    }
    // A show or film with no file at all is missing, or upcoming before anything has aired; a show with files is missing
    // the episodes whose placeholders have aired, named by season when they make up one season.
    public static string? TitleStatus(IReadOnlyCollection<MediaItem> members)
    {
        if (members.Count == 0 || !members.Any(x => x.IsVirtual)) return null;
        if (members.All(x => x.IsVirtual)) return SeasonStatus(members);
        var today = DateOnly.FromDateTime(DateTime.UtcNow);
        var aired = members.Where(x => x.IsVirtual && DateOnly.TryParse(x.AirDate, out var date) && date <= today).ToArray();
        if (aired.Length == 0) return null;
        var seasons = aired.Select(x => x.Season).Distinct().ToArray();
        return seasons.Length == 1 && seasons[0] is { } season && members.Where(x => x.Season == season).All(x => x.IsVirtual)
            ? (season == 0 ? "Specials" : "S" + season) + " missing" : $"{aired.Length} missing";
    }
    // The Missing category at any depth: titles and seasons with something missing, then a season's placeholders. Those
    // that have aired come first; a season that has not aired yet lists its upcoming episodes, which is why it was listed.
    public static List<LibraryCard> MissingOnly(IReadOnlyCollection<LibraryCard> cards)
    {
        if (!cards.Any(card => card.Level == "episode")) return cards.Where(card => card.Status is not null).ToList();
        var placeholders = cards.Where(card => card.Level == "episode" && card.Media.IsVirtual).ToList();
        var today = DateOnly.FromDateTime(DateTime.UtcNow);
        var aired = placeholders.Where(card => !(DateOnly.TryParse(card.Media.AirDate, out var date) && date > today)).ToList();
        return aired.Count > 0 ? aired : placeholders;
    }
    private static string SeasonCaption(IEnumerable<MediaItem> members)
    {
        var episodes = LibraryIdentity.EpisodeCount(members); var bonus = members.Count(x => x.IsBonus);
        return string.Join(" · ", new[] { episodes > 0 || bonus == 0 ? $"{episodes} episodes" : null, bonus > 0 ? $"{bonus} bonus {(bonus == 1 ? "clip" : "clips")}" : null }.Where(x => x is not null));
    }
    // Every file holding the same episode of a show, such as a colour and a black-and-white release, or the same film.
    public static MediaItem[] Versions(IEnumerable<MediaItem> source, MediaItem item)
    {
        if (item.Series is null)
        {
            // The provider identity narrows the library cheaply before part numbers are read from file names.
            if (LibraryIdentity.FilmIdentity(item) is not { } identity) return [item];
            var key = LibraryIdentity.TitleKey(item);
            return OrderVersions(source.Where(x => x.Series is null && LibraryIdentity.FilmIdentity(x) == identity && LibraryIdentity.TitleKey(x) == key));
        }
        return item.Season is null || item.Episode is null || item.NumberingConflict is not null ? [item] :
            OrderVersions(source.Where(x => !x.IsVirtual && x.NumberingConflict is null && LibraryIdentity.SameShow(x, item) && x.Season == item.Season && x.Episode == item.Episode && x.EpisodeEnd == item.EpisodeEnd));
    }
    private static MediaItem[] OrderVersions(IEnumerable<MediaItem> versions) =>
        versions.OrderBy(x => x.IsVirtual).ThenByDescending(x => x.Available).ThenBy(x => x.Path, StringComparer.OrdinalIgnoreCase).ToArray();
    // Whether two files are versions of one episode or film: the test of one pair that Versions makes of every file.
    public static bool IsVersionOf(MediaItem item, MediaItem other) => item.Id != other.Id && !item.IsVirtual && !other.IsVirtual && (item.Series is null
        ? LibraryIdentity.FilmIdentity(item) is { } identity && identity == LibraryIdentity.FilmIdentity(other) && LibraryIdentity.TitleKey(item) == LibraryIdentity.TitleKey(other)
        : item.Season is not null && item.Episode is not null && item.NumberingConflict is null && other.NumberingConflict is null &&
            other.Season == item.Season && other.Episode == item.Episode && other.EpisodeEnd == item.EpisodeEnd && LibraryIdentity.SameShow(item, other));
    // The copy of a film its card and page lead with: the copy chosen for it, otherwise the one played last, otherwise the
    // first available. Playback holds the library's played: and version: settings (LibraryStore.PlaybackSettings). A film
    // remembers the chosen copy's id: its label depends on which other copies are online, and a show's doesn't need to.
    public static MediaItem CurrentVersion(IReadOnlyCollection<MediaItem> versions, IReadOnlyDictionary<string, string>? playback)
    {
        var playable = versions.Where(x => x.Available && !x.IsVirtual).ToArray();
        if (playable.Length < 2) return playable.FirstOrDefault() ?? versions.First();
        if (playback?.GetValueOrDefault("version:" + LibraryIdentity.TitleKey(playable[0])) is { Length: > 0 } preferred &&
            playable.FirstOrDefault(x => x.Id == preferred) is { } chosen)
            return chosen;
        long Played(MediaItem x) => playback is not null && playback.TryGetValue("played:" + x.Id, out var value) && long.TryParse(value, out var time) ? time : 0;
        return playable.MaxBy(Played) is { } latest && Played(latest) > 0 ? latest : playable[0];
    }
    // Film cards led by the copy CurrentVersion picks, so a card's progress, artwork and page are that copy's.
    public static List<LibraryCard> WithCurrentVersions(IEnumerable<MediaItem> source, List<LibraryCard> cards, IReadOnlyDictionary<string, string>? playback)
    {
        if (!cards.Any(card => card is { Level: "movie", Versions: > 1 })) return cards;
        var films = source.Where(x => x.Series is null && !x.IsVirtual).ToLookup(LibraryIdentity.TitleKey);
        return cards.Select(card =>
        {
            if (card is not { Level: "movie", Versions: > 1 }) return card;
            var versions = OrderVersions(films[LibraryIdentity.TitleKey(card.Media)]);
            if (versions.Length < 2) return card;
            var current = CurrentVersion(versions, playback);
            return current.Id == card.Media.Id ? card : card with { Media = current, Poster = Existing([current.Poster, current.SeriesPoster]) ?? card.Poster };
        }).ToList();
    }
    // The words that tell one release apart from the others, read from the folders and file name below the
    // path they share: "BW" against "Color", or "1080p" against "720p". The file name stands in when nothing differs.
    public static string VersionLabel(MediaItem item, IReadOnlyCollection<MediaItem> versions)
    {
        if (versions.Count < 2) return "";
        // Copies of a film often sit in different folders or drives, so their file names tell them apart first.
        if (item.Series is null && FilmLabel(item, versions) is { } film) return film;
        var paths = versions.ToDictionary(v => v.Id, v => v.Path.Split(Path.DirectorySeparatorChar, Path.AltDirectorySeparatorChar));
        var shared = paths.Values.Min(parts => parts.Length) - 1;
        while (shared > 0 && paths.Values.Any(parts => !parts[shared - 1].Equals(paths[item.Id][shared - 1], StringComparison.OrdinalIgnoreCase))) shared--;
        string[] Tokens(string[] parts) => parts.Skip(shared).SkipLast(1).Append(Path.GetFileNameWithoutExtension(parts[^1]))
            .SelectMany(part => Regex.Split(part, @"[^\p{L}\p{N}]+")).Where(token => token.Length > 0).Distinct(StringComparer.OrdinalIgnoreCase).ToArray();
        var tokens = paths.ToDictionary(p => p.Key, p => Tokens(p.Value));
        var unique = tokens[item.Id].Where(token => tokens.All(other => other.Key == item.Id || !other.Value.Contains(token, StringComparer.OrdinalIgnoreCase))).Take(3).ToArray();
        return unique.Length > 0 ? string.Join(" ", unique) : Path.GetFileNameWithoutExtension(item.Path);
    }
    // A release's name from labels worked out where the files' paths are known, otherwise from its own path.
    private static string Label(MediaItem item, IReadOnlyCollection<MediaItem> versions, IReadOnlyDictionary<string, string>? labels) =>
        labels?.GetValueOrDefault(item.Id) ?? VersionLabel(item, versions);
    // The release name of each file of a show whose episode the files hold more than once, by file id: what the Version
    // pills of that episode's page call it, and what the show's version: setting holds once it is chosen. For a listing
    // whose files carry no paths (SharedLibrary), worked out from the library's own files.
    // The files a show's release names are read from: all of its episodes' files, available or not.
    public static IEnumerable<MediaItem> ShowFiles(IEnumerable<MediaItem> source, string showKey) =>
        source.Where(x => !x.IsVirtual && !x.IsExtra && x.Series is not null && LibraryIdentity.ShowKey(x) == showKey);
    public static Dictionary<string, string> EpisodeVersionLabels(IEnumerable<MediaItem> files)
    {
        var labels = new Dictionary<string, string>();
        foreach (var group in files.Where(x => !x.IsVirtual && x.Series is not null && x.Season is not null && x.Episode is not null && x.NumberingConflict is null)
            .GroupBy(x => (Show: LibraryIdentity.ShowKey(x), x.Season, x.Episode, x.EpisodeEnd)).Where(g => g.Count() > 1))
        {
            var versions = group.ToArray();
            foreach (var version in versions) labels[version.Id] = VersionLabel(version, versions);
        }
        return labels;
    }
    private static string? FilmLabel(MediaItem item, IReadOnlyCollection<MediaItem> versions)
    {
        static string[] Tokens(MediaItem x) => Regex.Split(Path.GetFileNameWithoutExtension(x.Path), @"[^\p{L}\p{N}]+").Where(token => token.Length > 0)
            .Distinct(StringComparer.OrdinalIgnoreCase).ToArray();
        var others = versions.Where(x => x.Id != item.Id).Select(Tokens).ToArray();
        var unique = Tokens(item).Where(token => others.All(other => !other.Contains(token, StringComparer.OrdinalIgnoreCase))).Take(3).ToArray();
        return unique.Length > 0 ? string.Join(" ", unique) : null;
    }
}
