using BlackPearl.Core;

static class HomeLibraryFixture
{
    public static void Run(Action<bool, string> check)
    {
        MediaItem Episode(string id, string show, int season, int number, string kind = "Show") =>
            new(id, "C:/private/" + id + ".mkv", show, kind, Series: show, Season: season, Episode: number, RuntimeMinutes: 24);
        MediaItem[] items = [
            Episode("a1", "Started show", 1, 1), Episode("a2", "Started show", 1, 2), Episode("a3", "Started show", 2, 1),
            Episode("done", "Finished show", 1, 1), Episode("anime", "New anime", 1, 1, "Anime"),
            Episode("new", "New show", 1, 1),
            new("film", "C:/private/film.mkv", "Paused movie", "Movie", RuntimeMinutes: 120),
            new("fresh", "C:/private/fresh.mkv", "New movie", "Movie"),
            new("missing", "C:/private/missing.mkv", "Unavailable", "Movie", Available: false),
            Episode("virtual", "Upcoming", 1, 1) with { IsVirtual = true },
            Episode("extra", "Bonus", 1, 1) with { IsExtra = true }];
        var playback = new Dictionary<string, string> { ["watched:a1"] = "true", ["watched:done"] = "true", ["position:film"] = "60000" };
        var home = LibraryHome.Browse(items, playback, 7);
        var continuing = home.Where(entry => entry.Section == "continue").ToArray();
        check(continuing.Length == 2 && continuing.Single(entry => entry.Card.Media.Series is not null).Card.Media.Id == "a2",
            "Home continues a started show at its next unwatched episode across seasons");
        check(continuing.Single(entry => entry.Card.Media.Id == "film").PositionMs == 60000, "Home preserves a paused movie's resume position");
        check(!home.Any(entry => entry.Section != "mystery" && entry.Card.Media.Id == "done"), "completed shows leave continue watching and suggestions");
        check(home.Where(entry => entry.Section == "suggestions").Select(entry => entry.Card.Media.Kind).ToHashSet().SetEquals(["Movie", "Show", "Anime"]),
            "suggestions mix unstarted movies, shows, and anime");
        check(home.All(entry => entry.Card.Media.Available && !entry.Card.Media.IsExtra && !entry.Card.Media.IsVirtual), "all Home sections exclude unavailable files, extras, and virtual episodes");
        playback["position:a3"] = "45000";
        check(LibraryHome.Browse(items, playback, 7).Single(entry => entry.Section == "continue" && entry.Card.Media.Series is not null).Card.Media.Id == "a3",
            "a partially watched later episode takes precedence over an earlier unwatched episode");
        var alternate = items.Append(items[0] with { Id = "alternate", Path = "C:/private/alternate.mkv" }).ToArray();
        check(LibraryHome.Browse(alternate, playback, 7).All(entry => entry.Section != "continue" || entry.Card.Media.Id != "alternate"),
            "watched state covers alternate files for the same logical episode");
        check(LibraryHome.Browse([], playback).Count == 0, "an empty library has no mystery pick");
        playback["played:film"] = "2000"; playback["played:a1"] = "1000";
        check(LibraryHome.Browse(items, playback, 7).First(entry => entry.Section == "continue").Card.Media.Id == "film", "the most recently played title leads continue watching");
        playback["played:a3"] = "3000";
        check(LibraryHome.Browse(items, playback, 7).First(entry => entry.Section == "continue").Card.Media.Series == "Started show", "any episode played later moves its show to the front");
        // Removed from Continue watching by hand: out of the row until one of its videos is played after that.
        var hiding = new Dictionary<string, string>(playback) { [LibraryHome.HiddenPrefix + "film"] = "2500" };
        string[] Continuing() => LibraryHome.Browse(items, hiding, 7).Where(entry => entry.Section == "continue").Select(entry => entry.Card.Media.Id).ToArray();
        check(Continuing() is ["a3"] && LibraryHome.Overview(items, hiding, 7) is var hidden && hidden.Removed == 1 && hidden.Seen.Any(title => title.Card.Media.Id == "film") &&
            !hidden.Unseen.Any(title => title.Card.Media.Id == "film") && !hidden.Entries.Any(entry => entry.Section == "suggestions" && entry.Card.Media.Id == "film"),
            "a film removed from Continue watching leaves the row and stays a started title, not a suggestion");
        string[] Waiting() => LibraryHome.Browse(items, hiding, 7).Where(entry => entry.Section == "unwatched").Select(entry => entry.Card.Media.Series ?? entry.Card.Media.Id).Order().ToArray();
        check(Waiting().SequenceEqual(new[] { "film", "fresh", "New anime", "New show" }.Order()), "an unfinished film removed from Continue watching is in Unwatched");
        check(SharedLibrary.Browse(items, new LibraryBrowseRequest(Home: true, Seed: 7), playback: hiding).Entries.Where(entry => entry.HomeSection == "continue").Select(entry => entry.Id).SequenceEqual(["a3"]),
            "a title removed from Continue watching leaves the phone's and the guests' Home too");
        hiding["played:film"] = "2600";
        check(LibraryHome.Browse(items, hiding, 7).Where(entry => entry.Section == "continue").Select(entry => (entry.Card.Media.Id, entry.PositionMs)).SequenceEqual([("a3", 45000L), ("film", 60000L)]),
            "a film played again after it was removed comes back, where it was");
        hiding[LibraryHome.HiddenPrefix + "a3"] = "3000";
        check(Continuing() is ["film"], "a show removed from Continue watching leaves the row");
        check(Waiting().SequenceEqual(new[] { "Started show", "fresh", "New anime", "New show" }.Order()),
            "an unfinished show removed from Continue watching is in Unwatched however much of it was watched, and a film played again leaves it");
        check(SharedLibrary.Browse(items, new LibraryBrowseRequest(Unwatched: true), playback: hiding).Entries.Single(entry => entry.Title == "Started show") is { Level: "series", Episodes: 3, HomeSection: "unwatched" },
            "the phone's unwatched list has the removed show too, with its episode count");
        hiding["played:a1"] = "3100";
        check(Continuing() is ["a3", "film"] && LibraryHome.Overview(items, hiding, 7).Removed == 0 && !Waiting().Contains("Started show"),
            "playing any of a removed show's episodes brings it back, out of Unwatched");
        hiding[LibraryHome.HiddenPrefix + "film"] = "9000"; hiding["watched:film"] = "true"; hiding["position:film"] = "0";
        check(LibraryHome.Overview(items, hiding, 7).Removed == 0 && !Waiting().Contains("film"), "a removed title finished since isn't counted as removed, nor unwatched: it would have left the row anyway");
        // A rewatch removed from Continue watching was finished once: it doesn't become unwatched.
        hiding[LibraryWatchProgress.RewatchPrefix + "film"] = "60000"; hiding[LibraryWatchProgress.RewatchPrefix + "done"] = "60000";
        hiding["played:done"] = "5000"; hiding[LibraryHome.HiddenPrefix + "done"] = "9000";
        check(LibraryHome.Overview(items, hiding, 7).Removed == 2 && !Waiting().Contains("film") && !Waiting().Contains("Finished show"),
            "a film or show being watched again and removed from Continue watching stays out of Unwatched");
        // Shuffle: an earlier episode left part-way, then a later one played after it.
        playback["position:a2"] = "86000"; playback["played:a2"] = "2500";
        HomeLibraryCard ShowCard() => LibraryHome.Browse(items, playback, 7).Single(entry => entry.Section == "continue" && entry.Card.Media.Series is not null);
        check(ShowCard() is { Card.Media.Id: "a3", PositionMs: 45000 }, "a show continues with the part-way episode played last, not the earliest one");
        playback["played:a2"] = "4000";
        check(ShowCard() is { Card.Media.Id: "a2", PositionMs: 86000 }, "going back to an earlier part-way episode makes it the show's card again");
        playback.Remove("played:a2"); playback.Remove("played:a3");
        check(ShowCard().Card.Media.Id == "a2", "part-way episodes with no play time keep episode order");
        playback.Remove("position:a2"); playback["played:a3"] = "3000";
        var overview = LibraryHome.Overview(items, playback, 7);
        check(overview.Unseen.Select(title => title.Card.Media.Id).Order().SequenceEqual(["anime", "fresh", "new"]), "Home reports every unstarted title for filters and counts");
        var seen = overview.Seen.ToDictionary(title => title.Card.Media.Series ?? title.Card.Media.Id);
        check(seen.Keys.ToHashSet().SetEquals(["Finished show", "Started show", "film"]) && seen["Finished show"].Finished &&
            !seen["Started show"].Finished && !seen["film"].Finished && seen["Started show"].Episodes == 3 && seen["film"].Minutes == 120,
            "Home lists the started titles to rewatch, with their facts and whether they were watched to the end");
        check(Enumerable.Range(0, 20).Select(seed => LibraryHome.Draw(overview.Seen, "Movie", MysteryLength.Any, seed)).All(title => title?.Card.Media.Id == "film") &&
            LibraryHome.Draw(overview.Seen, "Anime", MysteryLength.Any, 1) is null, "a rewatch draw keeps to the watched titles and the filters");
        // The draw's blanks start at random, but only where there is something to draw.
        var starts = Enumerable.Range(0, 200).Select(seed => LibraryHome.RandomFilters(overview.Unseen, overview.Seen, new Random(seed))).ToArray();
        check(starts.All(start => start is { } chosen && (chosen.Rewatch ? overview.Seen : overview.Unseen).Any(title => LibraryHome.Matches(title, chosen.Kind, chosen.Length))) &&
            starts.Distinct().Count() > 4 && starts.Any(start => start?.Rewatch == true) && starts.Any(start => start?.Rewatch == false) &&
            LibraryHome.RandomFilters([], [], new Random(1)) is null && LibraryHome.RandomFilters([], overview.Seen, new Random(1)) is { Rewatch: true },
            "the draw starts at a random type, length and pool that has a title to draw");
        // Draw another at random picks choices with another title to draw, while there is one.
        var watchedFilm = overview.Seen.Single(title => title.Card.Media.Id == "film");
        var others = Enumerable.Range(0, 200).Select(seed => LibraryHome.RandomFilters([], overview.Seen, new Random(seed), LibraryIdentity.TitleKey(watchedFilm.Card.Media))).ToArray();
        check(others.All(start => start is { } chosen && overview.Seen.Any(title => title != watchedFilm && LibraryHome.Matches(title, chosen.Kind, chosen.Length))) &&
            LibraryHome.RandomFilters([], [watchedFilm], new Random(1), LibraryIdentity.TitleKey(watchedFilm.Card.Media)) is { Rewatch: true },
            "a random draw picks choices with another title to draw, and the only title when there is no other");
        // Specials: a numberless pilot and a credit-free ending in season 0 sort before season 1, but aren't next in line.
        MediaItem[] specials = [
            Episode("p-s1", "Pilot show", 1, 1), Episode("p-s2a", "Pilot show", 2, 1), Episode("p-s2b", "Pilot show", 2, 2),
            new("pilot", "C:/private/pilot.mkv", "Pilot show", "Show", Series: "Pilot show", Season: 0, RuntimeMinutes: 30),
            Episode("p-nced", "Pilot show", 0, 9) with { IsBonus = true }];
        var specialPlayback = new Dictionary<string, string> { ["watched:p-s1"] = "true", ["watched:p-s2a"] = "true", ["position:pilot"] = "8000" };
        HomeLibraryCard? SpecialsCard() => LibraryHome.Browse(specials, specialPlayback, 7).SingleOrDefault(entry => entry.Section == "continue");
        check(SpecialsCard()?.Card.Media.Id == "p-s2b", "a show continues with its next regular episode, not an unwatched pilot or special in season 0");
        specialPlayback["watched:p-s2b"] = "true";
        check(SpecialsCard() is null, "a show with only specials left unwatched leaves continue watching");
        specialPlayback["position:pilot"] = "60000";
        check(SpecialsCard() is { Card.Media.Id: "pilot", PositionMs: 60000 }, "a special left part-way still continues");
        // Such a show is finished all the same: removed from Continue watching, it doesn't become unwatched.
        bool Unfinished(MediaItem[] source, IReadOnlyDictionary<string, string> settings)
        {
            var overview = LibraryHome.Overview(source, settings, 7);
            check(overview.Removed == 1, "the fixture's show was taken out of Continue watching");
            return overview.Entries.Any(entry => entry.Section == "unwatched");
        }
        var removedSpecial = new Dictionary<string, string>(specialPlayback) { [LibraryHome.HiddenPrefix + "pilot"] = "1" };
        check(!Unfinished(specials, removedSpecial), "a finished show removed with a special part-way stays out of Unwatched");
        removedSpecial.Remove("position:pilot"); removedSpecial["position:p-nced"] = "15000";
        check(!Unfinished(specials, removedSpecial), "a finished show removed with a bonus clip part-way stays out of Unwatched");
        removedSpecial["rewatch:p-s1"] = "60000";
        check(!Unfinished(specials, removedSpecial), "a rewatch removed with a bonus clip part-way stays out of Unwatched");
        removedSpecial["watched:p-s2b"] = "false";
        check(Unfinished(specials, removedSpecial), "a show removed with a bonus clip part-way and an episode left is in Unwatched");
        MediaItem[] onlySpecials = [Episode("ova1", "OVA show", 0, 1), Episode("ova2", "OVA show", 0, 2)];
        check(LibraryHome.Browse(onlySpecials, new Dictionary<string, string> { ["watched:ova1"] = "true" }, 7)
            .SingleOrDefault(entry => entry.Section == "continue")?.Card.Media.Id == "ova2", "a show with nothing but specials goes through them in order");
        check(Unfinished(onlySpecials, new Dictionary<string, string> { ["watched:ova1"] = "true", [LibraryHome.HiddenPrefix + "ova2"] = "1" }),
            "a show with nothing but specials, removed with one left, is in Unwatched");
        // Rewatching: every episode watched, some with an old place left from before they were marked.
        MediaItem[] again = [Episode("r1", "Again show", 1, 1), Episode("r2", "Again show", 1, 2), Episode("r3", "Again show", 2, 1),
            new("rfilm", "C:/private/rfilm.mkv", "Again film", "Movie", RuntimeMinutes: 100)];
        var rewatch = new Dictionary<string, string> { ["watched:r1"] = "true", ["watched:r2"] = "true", ["watched:r3"] = "true", ["watched:rfilm"] = "true",
            ["played:r1"] = "100", ["played:r2"] = "200", ["played:r3"] = "300", ["position:r2"] = "500000", ["position:rfilm"] = "700000" };
        HomeLibraryCard[] Again() => LibraryHome.Browse(again, rewatch, 7).Where(entry => entry.Section == "continue").ToArray();
        check(Again().Length == 0, "a finished show and film stay out of continue watching, whatever old places they keep");
        rewatch["rewatch:r1"] = "300000"; rewatch["played:r1"] = "400";
        check(Again() is [{ Card.Media.Id: "r1", PositionMs: 300000 }], "a show watched again continues with the episode rewatched last, at its place in the rewatch");
        rewatch["rewatch:r1"] = "0";
        check(Again() is [{ Card.Media.Id: "r2", PositionMs: 0 }], "a rewatched episode seen to the end moves the show on to the next one, from its start");
        rewatch["rewatch:r3"] = "0"; rewatch["played:r3"] = "500";
        check(Again().Length == 0, "a rewatch that reached the last episode leaves continue watching");
        rewatch["rewatch:rfilm"] = "60000"; rewatch["played:rfilm"] = "600";
        check(Again() is [{ Card.Media.Id: "rfilm", PositionMs: 60000 }], "a film watched again continues at its place in the rewatch");
        rewatch["rewatch:rfilm"] = "0";
        check(Again().Length == 0, "a film rewatched to the end leaves continue watching");
        again = [.. again, Episode("r4", "Again show", 2, 2)];
        check(Again() is [{ Card.Media.Id: "r4", PositionMs: 0 }], "a new episode of a show being rewatched comes first, as for any show not finished");
        // A replay before the rest of the show was watched for the first time: finishing the show ends it.
        MediaItem[] early = [Episode("e1", "Early show", 1, 1), Episode("e2", "Early show", 1, 2), Episode("e3", "Early show", 1, 3)];
        var earlyPlayback = new Dictionary<string, string> { ["watched:e1"] = "true", ["watched:e2"] = "true", ["watched:e3"] = "true",
            ["played:e1"] = "100", ["rewatch:e1"] = "0", ["played:e2"] = "200", ["played:e3"] = "300" };
        HomeLibraryCard[] Early() => LibraryHome.Browse(early, earlyPlayback, 7).Where(entry => entry.Section == "continue").ToArray();
        check(Early().Length == 0, "a show finished after one of its episodes was replayed stays out of continue watching");
        earlyPlayback["rewatch:e1"] = "400000";
        check(Early().Length == 0, "a replay left part-way before the show was finished is over once it is");
        earlyPlayback["played:e1"] = "400";
        check(Early() is [{ Card.Media.Id: "e1", PositionMs: 400000 }], "the same replay, played again after the show was finished, is a rewatch");
        check(LibraryWatchProgress.Resume(rewatch.GetValueOrDefault, "r2", watched: true) == 0 && LibraryWatchProgress.Resume(rewatch.GetValueOrDefault, "r2", watched: false) == 500000,
            "a watched video picks up at its rewatch, not at a place left from before it was marked");
        var mysteryIds = Enumerable.Range(0, 100).Select(seed => LibraryHome.Browse(items, playback, seed).Single(entry => entry.Section == "mystery").Card.Media.Id).ToHashSet();
        check(mysteryIds.Contains("anime") && mysteryIds.Contains("fresh") && mysteryIds.Contains("a1"), "mystery can pick movies, shows, and anime with one chance per title");
        var request = new LibraryBrowseRequest(Home: true, Seed: 7);
        var first = SharedLibrary.Browse(items, request, playback: playback);
        check(first.Location == "Home" && first.Entries.Any(entry => entry.HomeSection == "continue" && entry.PositionMs == 60000), "guest Home shares host progress and section labels");
        check(!Wire.Serialize(first).Contains("private") && !Wire.Serialize(first).Contains("position:"), "guest Home keeps host paths and private settings out of the wire response");
        var many = Enumerable.Range(0, 30).Select(index => new MediaItem("film" + index, "", "Film " + index, LibraryHome.Kinds[index % 3], RuntimeMinutes: 20 + index * 5)).ToArray();
        var beforeMetadata = LibraryHome.Browse(many, seed: 7);
        var afterMetadata = LibraryHome.Browse(many.Reverse().Select((item, index) => item with { Title = "Corrected title " + index, Overview = "New overview" }), seed: 7);
        check(beforeMetadata.Select(entry => (entry.Section, entry.Card.Media.Id)).SequenceEqual(afterMetadata.Select(entry => (entry.Section, entry.Card.Media.Id))),
            "background metadata and source-order changes preserve suggestion order and the mystery pick");
        var rows = LibraryHome.Browse(many, seed: 7).Where(entry => entry.Section == "suggestions").ToArray();
        check(LibraryHome.Kinds.All(kind => rows.Count(entry => entry.Card.Media.Kind == kind) == LibraryHome.SuggestionsPerKind) &&
            rows.Select(entry => entry.Card.Media.Kind).Distinct().SequenceEqual(LibraryHome.Kinds), "each category gets its own row of suggestions in a fixed order");
        var reshuffled = LibraryHome.Overview(many, seed: 7, rowSeeds: new Dictionary<string, int> { ["Movie"] = 99 }).Entries.Where(entry => entry.Section == "suggestions").ToArray();
        check(rows.Where(entry => entry.Card.Media.Kind != "Movie").Select(entry => entry.Card.Media.Id).SequenceEqual(reshuffled.Where(entry => entry.Card.Media.Kind != "Movie").Select(entry => entry.Card.Media.Id)) &&
            !rows.Where(entry => entry.Card.Media.Kind == "Movie").Select(entry => entry.Card.Media.Id).SequenceEqual(reshuffled.Where(entry => entry.Card.Media.Kind == "Movie").Select(entry => entry.Card.Media.Id)),
            "new suggestions for one category leave the other rows unchanged");
        var pool = LibraryHome.Overview(many).Unseen;
        check(Enumerable.Range(0, 40).Select(seed => LibraryHome.Draw(pool, "Anime", MysteryLength.Short, seed)).All(title => title is { Card.Media.Kind: "Anime", Minutes: <= 30 }) &&
            LibraryHome.Draw(pool, "Movie", MysteryLength.LongNight, 1) is { Minutes: > 120 } &&
            LibraryHome.Draw(pool, "Anime", MysteryLength.Short, 1, LibraryIdentity.ShowKey(many[0]))?.Card.Media.Id == "film0",
            "mystery draws respect type and length, and offer the only match again rather than nothing");
        var draws = Enumerable.Range(0, 20).Select(seed => LibraryHome.Draw(pool, null, MysteryLength.Any, seed, LibraryIdentity.ShowKey(many[0]))).ToArray();
        check(draws.All(title => title is not null && title.Card.Media.Id != "film0"), "drawing another card avoids the current pick");
        // A guest's draw in the host's library: the host's own unstarted titles, the same filters and the same pick as the host's Home.
        var shared = SharedLibrary.Draw(many, new(Kind: "Anime", Length: MysteryLength.Evening, Seed: 3));
        check(shared is { Entry.HomeSection: "draw", Entry.Kind: "Anime", Matches: 7, Unseen: 30 } && shared.Entry.RuntimeMinutes <= 120 &&
            shared.Entry.Id == LibraryHome.Draw(pool, "Anime", MysteryLength.Evening, 3)?.Card.Media.Id,
            "a guest's draw matches the host's own draw for the same filters and draw number");
        check(SharedLibrary.Draw(many, new(Kind: "Anime", Seed: 99, Current: shared.Entry!.Id)).Entry?.Id == shared.Entry.Id &&
            SharedLibrary.Draw(many, new(Kind: "Anime", Length: MysteryLength.Evening, Seed: 99, Current: shared.Entry.Id, Redraw: true)).Entry?.Id is { } redrawn && redrawn != shared.Entry.Id,
            "a guest's pick stays while it still fits a new filter, and Draw another changes it");
        check(SharedLibrary.Draw(items, new(Kind: "Movie", Length: MysteryLength.LongNight), playback: playback) is { Entry: null, Matches: 0, Unseen: 3 } &&
            SharedLibrary.Draw([], new()) is { Entry: null, Unseen: 0 }, "a guest's draw says when nothing matches, and when nothing is unstarted");
        var series = SharedLibrary.Draw(items, new(Kind: "Show"), playback: playback);
        check(series.Entry is { Id: "new", Level: "series", Episodes: 1 } && !Wire.Serialize(series).Contains("private"),
            "a guest's drawn series carries its episode count and no host paths");
        check(SharedLibrary.Browse(items, request, playback: playback).Entries.Single(entry => entry.HomeSection == "suggestions" && entry.Id == "new").Episodes == 1 &&
            SharedLibrary.Browse(many, request).Entries.All(entry => entry.Year is null) && SharedLibrary.Browse([new("dated", "", "Dated", "Movie", 1999)], request).Entries[0].Year == 1999,
            "guest Home entries carry episode counts and years like the host's Home");
        foreach (var invalid in new LibraryDrawRequest[] { new(Kind: "Music"), new(Length: (MysteryLength)9), new(Current: new string('x', 129)) })
        {
            var rejected = false;
            try { SharedLibrary.Draw(many, invalid); } catch (InvalidDataException) { rejected = true; }
            check(rejected, "an invalid draw request is rejected: " + invalid);
        }
        var homeCount = LibraryHome.Kinds.Length * LibraryHome.SuggestionsPerKind + 1 + Math.Min(many.Length, LibraryHome.UnwatchedLimit);
        var pageCount = (int)Math.Ceiling(homeCount / (double)SharedLibrary.PageSize);
        var pages = Enumerable.Range(0, pageCount).Select(page => SharedLibrary.Browse(many, request with { Page = page })).ToArray();
        check(pages.Sum(page => page.Entries.Length) == homeCount && pages.SelectMany(page => page.Entries).Count(entry => entry.HomeSection == "mystery") == 1 &&
            pages.SelectMany(page => page.Entries).Count(entry => entry.HomeSection == "unwatched") == Math.Min(many.Length, LibraryHome.UnwatchedLimit),
            "guest Home pagination includes every category row, one mystery pick and the unwatched row");
        check(pages.SelectMany(page => page.Entries).Where(entry => entry.HomeSection == "suggestions").Select(entry => entry.Id).Distinct().Count() == LibraryHome.Kinds.Length * LibraryHome.SuggestionsPerKind,
            "seeded guest suggestions remain stable across pages");
        var unicode = many.Select(item => item with { Title = new string('界', 180), Overview = new string('界', 1000) }).ToArray();
        var illustrated = SharedLibrary.Browse(unicode, request, _ => new string('+', 5400));
        check(System.Text.Encoding.UTF8.GetByteCount(Wire.Serialize(new WireMessage("catalog-page", Number: long.MaxValue, Data: Wire.Serialize(illustrated)))) < 65536,
            "guest Home stays within the peer transport budget with Unicode and escaped posters");
        Unwatched(check);
    }

    // Home's Unwatched row: every unstarted title, newest first by its newest file, and the full list behind it.
    static void Unwatched(Action<bool, string> check)
    {
        MediaItem Episode(string id, string show, int season, int number) =>
            new(id, "C:/private/" + id + ".mkv", show, "Show", Series: show, Season: season, Episode: number, RuntimeMinutes: 24);
        MediaItem[] items = [
            new("old", "C:/private/old.mkv", "Old film", "Movie"), new("recent", "C:/private/recent.mkv", "Recent film", "Movie"),
            new("undated", "C:/private/undated.mkv", "Undated film", "Movie"), new("seen", "C:/private/seen.mkv", "Seen film", "Movie"),
            Episode("s1", "Slow show", 1, 1), Episode("s2", "Slow show", 1, 2), Episode("p1", "Paused show", 1, 1),
            new("song", "C:/private/song.flac", "Song", "Music", Series: "Album", Episode: 1)];
        var playback = new Dictionary<string, string>
        {
            ["added:old"] = "1000", ["added:recent"] = "5000", ["added:seen"] = "9000", ["watched:seen"] = "true",
            // A show is as new as its newest episode.
            ["added:s1"] = "500", ["added:s2"] = "7000", ["added:p1"] = "8000", ["position:p1"] = "60000",
        };
        var home = LibraryHome.Overview(items, playback);
        var row = home.Entries.Where(entry => entry.Section == "unwatched").Select(entry => entry.Card.Media.Series ?? entry.Card.Media.Id).ToArray();
        check(row.SequenceEqual(["Slow show", "recent", "old", "undated"]),
            "the Unwatched row lists unstarted titles newest first, a show by its newest episode, titles without a date last");
        check(LibraryHome.Overview(items.Reverse().Append(new("undated2", "C:/private/undated2.mkv", "Another undated", "Movie")), playback).Entries
            .Where(entry => entry.Section == "unwatched").Select(entry => entry.Card.Media.Id).Where(id => id.StartsWith("undated", StringComparison.Ordinal))
            .SequenceEqual(LibraryHome.Overview(items.Append(new("undated2", "C:/private/undated2.mkv", "Renamed undated", "Movie")), playback).Entries
            .Where(entry => entry.Section == "unwatched").Select(entry => entry.Card.Media.Id).Where(id => id.StartsWith("undated", StringComparison.Ordinal))),
            "undated titles keep their order when the library's order or their titles change");
        check(home.Unseen.Select(title => title.Card.Media.Series ?? title.Card.Media.Id).SequenceEqual(row) && home.Unseen[0].AddedAt == 7000,
            "Home's unstarted titles come newest first, with the date they were added");
        var many = Enumerable.Range(0, LibraryHome.UnwatchedLimit + 12).Select(index => new MediaItem("m" + index, "", "Film " + index, "Movie")).ToArray();
        var dated = many.ToDictionary(item => "added:" + item.Id, item => item.Id[1..]);
        check(LibraryHome.Overview(many, dated).Entries.Where(entry => entry.Section == "unwatched").Select(entry => entry.Card.Media.Id)
            .SequenceEqual(Enumerable.Range(12, LibraryHome.UnwatchedLimit).Reverse().Select(index => "m" + index)), "the Unwatched row shows the newest titles up to its limit");
        // m0 is the oldest, well past the limit.
        var dropped = new Dictionary<string, string>(dated) { ["position:m0"] = "60000", ["played:m0"] = "1", [LibraryHome.HiddenPrefix + "m0"] = "2" };
        check(LibraryHome.Overview(many, dropped).Entries.Where(entry => entry.Section == "unwatched").Select(entry => entry.Card.Media.Id)
            .SequenceEqual(Enumerable.Range(12, LibraryHome.UnwatchedLimit).Reverse().Append(0).Select(index => "m" + index)),
            "an unfinished title removed from Continue watching is in the Unwatched row even when its files are older than the row's limit reaches");
        // The phone's See all: every unstarted title, in pages, newest first.
        var request = new LibraryBrowseRequest(Unwatched: true);
        var first = SharedLibrary.Browse(many, request, playback: dated, pageSize: 40);
        var second = SharedLibrary.Browse(many, request with { Page = 1 }, playback: dated, pageSize: 40);
        check(first is { Location: "Unwatched", Total: 42 } && first.Entries.Length == 40 && second.Entries.Length == 2 &&
            first.Entries.Concat(second.Entries).Select(entry => entry.Id).SequenceEqual(Enumerable.Range(0, 42).Reverse().Select(index => "m" + index)) &&
            first.Entries.All(entry => entry.HomeSection == "unwatched"), "the unwatched list pages through every unstarted title, newest first");
        check(SharedLibrary.Browse(items, request, playback: playback).Entries.Single(entry => entry.Level == "series").Episodes == 2,
            "a show in the unwatched list carries its episode count");

        // Marking: a show or a season marks its episodes; clearing a film clears its other copies too.
        var episodes = new[] { Episode("e1", "Marked", 1, 1), Episode("e2", "Marked", 1, 2), Episode("e3", "Marked", 2, 1), Episode("x1", "Other", 1, 1),
            Episode("bonus", "Marked", 1, 3) with { IsExtra = true } };
        check(LibraryWatchProgress.Marked(episodes, episodes[0], "series", null, true).Order().SequenceEqual(["e1", "e2", "e3"]),
            "marking a show marks every episode of it");
        check(LibraryWatchProgress.Marked(episodes, episodes[0], "season", 1, true).Order().SequenceEqual(["e1", "e2"]) &&
            LibraryWatchProgress.Marked(episodes, episodes[2], "season", 2, false).SequenceEqual(["e3"]),
            "marking a season marks only that season's episodes");
        check(LibraryWatchProgress.Marked(episodes, episodes[1], "episode", null, true).SequenceEqual(["e2"]), "marking an episode marks only it");
        MediaItem[] copies = [new("cut", "C:/private/a.mkv", "Film", "Movie", 2001, MetadataProvider: "tmdb", MetadataId: 42, Matched: true), new("remux", "C:/private/b.mkv", "Film", "Movie", 2001, MetadataProvider: "tmdb", MetadataId: 42, Matched: true)];
        check(LibraryWatchProgress.Marked(copies, copies[0], "movie", null, false).Order().SequenceEqual(["cut", "remux"]) &&
            LibraryWatchProgress.Marked(copies, copies[0], "movie", null, true).SequenceEqual(["cut"]),
            "clearing a film's mark clears its other copies; marking it marks only the copy");

        // Dates come from the files' creation times, once, and skip what isn't a video file on disk.
        var directory = Path.Combine(Path.GetTempPath(), "blackpearl-added-" + Guid.NewGuid().ToString("N"));
        Directory.CreateDirectory(directory);
        try
        {
            var store = new LibraryStore(directory);
            var file = Path.Combine(directory, "arrived.mkv");
            File.WriteAllText(file, "x");
            var created = new DateTime(2025, 3, 4, 5, 6, 7, DateTimeKind.Utc);
            File.SetCreationTimeUtc(file, created);
            MediaItem[] listed = [new("arrived", file, "Arrived", "Movie"), new("gone", Path.Combine(directory, "gone.mkv"), "Gone", "Movie"),
                new("away", file, "Away", "Movie", Available: false), new("track", file, "Track", "Music", Series: "Album")];
            check(LibraryAdded.Record(store, listed) == 1 && store.Setting("added:arrived") == new DateTimeOffset(created).ToUnixTimeMilliseconds().ToString() &&
                store.Setting("added:gone") is null && store.Setting("added:away") is null && store.Setting("added:track") is null,
                "a video's added date is its file's creation time, recorded only for videos whose file is there");
            File.SetCreationTimeUtc(file, created.AddDays(3));
            check(LibraryAdded.Record(store, listed) == 0 && LibraryAdded.At(store.PlaybackSettings(), "arrived") == new DateTimeOffset(created).ToUnixTimeMilliseconds(),
                "a recorded date is kept, and reaches Home with the watched marks");
            store.Save(listed[2]); store.Setting("added:away", "5");
            check(store.RemoveUnavailable(["away"]) == 1 && store.Setting("added:away") is null && store.Setting("added:arrived") is not null,
                "removing a video whose file is gone also removes its added date");
        }
        finally { try { Directory.Delete(directory, true); } catch (IOException) { } }
    }
}
