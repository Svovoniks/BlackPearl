using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Threading;
using BlackPearl.Core;

namespace BlackPearl.Desktop;

public partial class MainWindow
{
    private LibraryBrowseRequest guestBrowse = new();
    private long guestBrowseRequest;
    private bool guestBrowsePending, updatingLibraryPermission;
    private DateTime guestBrowseSent;
    private string? guestLibraryNotice;
    private CancellationTokenSource? guestSearchCancellation;
    private readonly LibraryCardCollection guestLibraryCards = [];
    private readonly Dictionary<LibraryBrowseRequest, CachedHostBrowse> guestLibraryCache = [];
    private CachedHostBrowse? guestCurrentBrowse;
    private bool guestHadLibraryLease;
    private string? guestParentTitle;
    private sealed class CachedHostBrowse
    {
        public DateTime Created { get; } = DateTime.UtcNow;
        public List<LibraryCardView> Cards { get; } = [];
        public int Total, NextPage;
        public string Location = "All titles";
    }
    private readonly DispatcherTimer guestBrowseTimer = new() { Interval = TimeSpan.FromSeconds(5) };
    // Showing someone else's library in place of this app's own: only while the user chose to look through it.
    private bool GuestLibrary => browsedOwner is not null && room?.Identity is { } identity && browsedOwner != identity.Peer;
    // The library being browsed as its owner's app describes it, if it has.
    private LibraryShareInfo? OwnerLibrary => browsedOwner is { } owner ? room?.LibraryOf(owner) : null;
    private bool OwnsLibrary => room?.IsConnected == true && OwnerLibrary?.Activity?.Peer == room.Identity?.Peer;
    private void InitializeSharedLibrary()
    {
        guestBrowseTimer.Tick += (_, _) =>
        {
            if (guestBrowsePending && DateTime.UtcNow - guestBrowseSent > TimeSpan.FromSeconds(15))
            { guestBrowsePending = false; guestLibraryNotice = LibraryOwnerName + "’s app did not respond. Select a category or search to try again."; }
            if (currentPage is "Home" or "Library" or "Details" && OwnsLibrary) TryLibraryCommand(new("catalog-renew"));
            RefreshSharedLibrary();
        };
        guestBrowseTimer.Start();
    }
    private void TryLibraryCommand(WireMessage message)
    {
        try
        {
            if (room is not { } client || browsedOwner is not { } owner) throw new IOException("Choose a library to browse first.");
            client.SendCatalog(owner, message);
        }
        catch (IOException ex) { guestBrowsePending = false; guestLibraryNotice = ex.Message; SetStatus(ex.Message); }
    }
    private void RefreshSharedLibrary()
    {
        if (GuestLibraryStatus is null) return;
        // Their name is kept while they are here, so the message after they leave can still name them.
        if (browsedOwner is { } named && room?.Snapshot?.People.FirstOrDefault(person => person.Id == named)?.Name is { } present) browsedOwnerName = present;
        // They left the room or stopped sharing their library: go back to this app's own rather than sit in an empty one.
        if (GuestLibrary && room is { IsConnected: true } client && browsedOwner is { } chosen)
        {
            var left = client.Snapshot is { } state && state.People.All(person => person.Id != chosen);
            if (left || client.IsLinked(chosen) && client.LibraryOf(chosen) is { Browsing: false })
            {
                var name = LibraryOwnerName; var whose = HostLibraryName;
                LeaveStreamerLibrary(); SetStatus(left ? name + " left the room, so you're back in your own library." : whose + " is no longer shared with the room.");
                return;
            }
        }
        var guest = GuestLibrary;
        if (guest && !OwnsLibrary && !guestBrowsePending) ClearHostArtworkRequests();
        ApplyLibraryMode();
        // The room closed: back to this app's own library.
        if (browsedOwner is not null && !guest) { browsedOwner = null; RefreshSavedItems(); }
        RefreshLibraryPicker();
        GuestLibraryStatus.Visibility = guest ? Visibility.Visible : Visibility.Collapsed;
        // While browsing someone else's, the banner about this app's own library would only be in the way.
        HostLibraryActivity.Visibility = room?.IsConnected == true && !guest ? Visibility.Visible : Visibility.Collapsed;
        StreamerLibraryOffer.Visibility = guest || CanBrowseStreamerLibrary ? Visibility.Visible : Visibility.Collapsed;
        StreamerLibraryOfferText.Text = guest ? "You're looking through " + HostLibraryName : StreamerName + " lets the room browse their library";
        BrowseStreamerLibraryButton.Content = guest ? "Back to my library" : "Browse " + StreamerName + "’s library";
        var own = room?.OwnLibrary;
        var activity = own?.Activity;
        HostLibraryActivityText.Text = activity is null ? own?.Browsing == true
            ? "Nobody is browsing your library. People in the room can choose it in their sidebar."
            : "People in the room can’t browse your library. Turn it on in room settings."
            : $"{activity.Name} is browsing · {activity.Location}" + (activity.Query.Length == 0 ? "" : $" · Search: {activity.Query}");
        RefreshGuestMirror(activity);
        if (!guest)
        {
            if (currentPage == "Home" && homeShowsGuestLibrary) RefreshHome();
            if (PosterGrid.ItemsSource == guestLibraryCards)
            {
                PosterGrid.ItemsSource = libraryCards;
                guestLibraryCache.Clear(); guestLibraryCards.Clear(); guestCurrentBrowse = null;
                if (currentPage == "Library") FilterLibrary();
            }
            return;
        }
        librarySearchCancellation?.Cancel();
        PosterGrid.ItemsSource = guestLibraryCards;
        EmptyLibrary.Visibility = NoResults.Visibility = SeasonInformation.Visibility = Visibility.Collapsed;
        var shared = OwnerLibrary;
        var connected = room?.IsConnected == true && room.IsLinked(browsedOwner!) && shared is not null;
        var allowed = connected && shared!.Browsing;
        // Who is browsing the owner's library, as the owner's app tells it.
        var browsing = shared?.Activity;
        if (guestHadLibraryLease && !OwnsLibrary)
        {
            guestLibraryCards.Clear(); guestLibraryCache.Clear(); guestCurrentBrowse = null;
            guestBrowsePending = false; ++guestBrowseRequest;
            guestLibraryNotice = "Browsing session ended. Search or select a category to browse again.";
        }
        guestHadLibraryLease = OwnsLibrary;
        if (!allowed || browsing is not null && !OwnsLibrary)
        {
            guestLibraryCards.Clear(); guestLibraryCache.Clear(); guestCurrentBrowse = null;
            guestBrowsePending = false; ++guestBrowseRequest;
        }
        GuestLibraryStatus.Text = room?.IsConnected != true ? "Disconnected from the room. Rejoin it to browse their library."
            : !connected ? "Connecting to " + LibraryOwnerName + "…"
            : !allowed ? LibraryOwnerName + " has turned off library sharing. They can turn it on in room settings."
            : guestLibraryNotice is not null ? guestLibraryNotice
            : browsing is not null && !OwnsLibrary ? $"{browsing.Name} is browsing now. Their library will load when the slot is available."
            : guestBrowsePending && guestLibraryCards.Count == 0 ? "Loading " + HostLibraryName + "…"
            : HostLibraryName;
        // The banner above already names whose library this is; the line shows only when it has more to say.
        GuestLibraryStatus.Visibility = GuestLibraryStatus.Text == HostLibraryName ? Visibility.Collapsed : Visibility.Visible;
        if (currentPage == "Home") RenderGuestHome();
        if (allowed && (browsing is null || OwnsLibrary) && currentPage is "Home" or "Library" &&
            !guestBrowsePending && guestCurrentBrowse is null && guestLibraryNotice is null)
            RequestHostLibrary();
    }
    private async Task FilterHostLibraryAsync(bool debounce)
    {
        guestSearchCancellation?.Cancel();
        using var request = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
        guestSearchCancellation = request;
        try
        {
            if (debounce) await Task.Delay(200, request.Token);
            if (!request.IsCancellationRequested && GuestLibrary && currentPage == "Library") FilterHostLibrary();
        }
        catch (OperationCanceledException) when (request.IsCancellationRequested) { }
        finally { if (guestSearchCancellation == request) guestSearchCancellation = null; }
    }
    private void FilterHostLibrary()
    {
        if (!GuestLibrary || currentPage != "Library") return;
        guestLibraryNotice = null;
        // Only Search sends text; a category or show lists everything in it.
        var query = librarySearch ? SearchBox.Text.Trim() : "";
        guestBrowse = guestBrowse with { Query = query[..Math.Min(query.Length, 100)], Page = 0, Category = librarySearch ? SearchCategory() : guestBrowse.Category };
        ApplyLibraryMode();
        SearchHint.Text = "Search " + HostLibraryName;
        ClearSearchButton.Visibility = SearchBox.Text.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
        UpdateHostBreadcrumbs(); UpdateLibraryCategorySelection(true);
        var key = guestBrowse with { Page = 0 };
        LibraryScroll.ScrollToTop();
        if (guestLibraryCache.TryGetValue(key, out var cached) && DateTime.UtcNow - cached.Created < TimeSpan.FromMinutes(2) && OwnsLibrary)
        {
            ++guestBrowseRequest; guestBrowsePending = false; guestCurrentBrowse = cached;
            ShowCachedHostBrowse(); return;
        }
        guestLibraryCards.Clear(); guestCurrentBrowse = null;
        RequestHostLibrary();
    }
    private void RequestHostLibrary(bool more = false)
    {
        if (!GuestLibrary || currentPage is not ("Home" or "Library") || room?.IsConnected != true || !room.IsLinked(browsedOwner!) ||
            OwnerLibrary is not { Browsing: true } owner || owner.Activity is not null && !OwnsLibrary || more && guestBrowsePending) return;
        guestLibraryNotice = null; guestBrowsePending = true; guestBrowseSent = DateTime.UtcNow;
        guestBrowse = guestBrowse with { Page = more ? guestCurrentBrowse?.NextPage ?? 0 : 0 };
        TryLibraryCommand(new("catalog-browse", Number: ++guestBrowseRequest, Data: Wire.Serialize(guestBrowse)));
        RefreshSharedLibrary();
    }
    private void ReceiveHostLibrary(WireMessage message)
    {
        if (message.Number != guestBrowseRequest || message.Sender != browsedOwner || currentPage is not ("Home" or "Library" or "Details") || !GuestLibrary) return;
        guestBrowsePending = false;
        if (message.Type == "catalog-error") { guestLibraryNotice = message.Text; SetStatus(message.Text ?? "Library request failed."); RefreshSharedLibrary(); return; }
        if (!OwnsLibrary) { RefreshSharedLibrary(); return; }
        var page = Wire.Read<LibraryBrowsePage>(message.Data!);
        if (page.Page != guestBrowse.Page && page.Total > 0)
        {
            // The host collection shrank while scrolling. Restart this location.
            guestLibraryCache.Remove(guestBrowse with { Page = 0 }); guestCurrentBrowse = null; guestLibraryCards.Clear();
            RequestHostLibrary(); return;
        }
        var key = guestBrowse with { Page = 0 };
        if (page.Page == 0 || guestCurrentBrowse is null)
        {
            if (guestLibraryCache.Count >= 32) guestLibraryCache.Remove(guestLibraryCache.MinBy(pair => pair.Value.Created).Key);
            guestLibraryCache[key] = guestCurrentBrowse = new();
            guestLibraryCards.Clear();
        }
        var cache = guestCurrentBrowse;
        cache.Total = page.Total; cache.NextPage = page.Page + 1; cache.Location = page.Location;
        var cards = page.Entries.Select(LibraryCardView.FromSharedEntry)
            .Where(card => !cache.Cards.Any(existing => existing.Card.Media.Id == card.Card.Media.Id && existing.Card.Level == card.Card.Level && existing.HomeSection == card.HomeSection)).ToArray();
        foreach (var card in cards) card.RemoteArtworkLoader = () => LoadHostArtwork(card.Card);
        cache.Cards.AddRange(cards); guestLibraryCards.AddBatch(cards);
        ScheduleGuestView();
        guestLibraryNotice = page.Total == 0 ? guestBrowse.Home ? LibraryOwnerName + " has no available titles to watch." : "No matching titles. Try another search or category." : null;
        UpdateHostResultCount(); UpdateHostBreadcrumbs(); RefreshSharedLibrary();
        if (currentPage == "Home") LoadMoreHostTitles();
        else Dispatcher.BeginInvoke(DispatcherPriority.Loaded, new Action(LoadMoreHostTitles));
    }
    private void ShowCachedHostBrowse()
    {
        guestLibraryCards.Clear(); guestLibraryCards.AddBatch(guestCurrentBrowse!.Cards);
        PosterGrid.ItemsSource = guestLibraryCards;
        UpdateHostResultCount(); UpdateHostBreadcrumbs();
        ScheduleGuestView();
        // Renew host activity even when the data is already cached.
        TryLibraryCommand(new("catalog-view", Target: guestBrowse.ParentId, Data: Wire.Serialize(guestBrowse with { Page = 0 })));
        RefreshSharedLibrary();
        Dispatcher.BeginInvoke(DispatcherPriority.Loaded, new Action(LoadMoreHostTitles));
    }
    private void UpdateHostResultCount() => ResultCount.Text = $"{guestCurrentBrowse?.Total ?? 0} items";
    private void LibraryScrollChanged(object sender, ScrollChangedEventArgs e)
    {
        if (GuestLibrary) { LoadMoreHostTitles(); ScheduleGuestView(); }
        else if (mirroredPointer is not null) PlaceGuestPointer();
    }
    private void LoadMoreHostTitles()
    {
        if (!GuestLibrary || currentPage is not ("Home" or "Library") || !OwnsLibrary || guestBrowsePending ||
            guestLibraryNotice is not null || guestCurrentBrowse is not { } cache ||
            cache.NextPage * SharedLibrary.PageSize >= cache.Total) return;
        if (currentPage == "Home") { RequestHostLibrary(more: true); return; }
        if (PosterGrid.Template.FindName("LibraryScroll", PosterGrid) is ScrollViewer scroll &&
            scroll.VerticalOffset + scroll.ViewportHeight + 660 >= scroll.ExtentHeight)
            RequestHostLibrary(more: true);
    }
    private void ReleaseHostLibrary()
    {
        guestSearchCancellation?.Cancel();
        ClearHostArtworkRequests(); guestHoveredId = null; guestPointer = sentGuestPointer = null; guestPointerDelay.Stop();
        guestHadLibraryLease = false;
        if (GuestLibrary && (OwnsLibrary || guestBrowsePending)) TryLibraryCommand(new("catalog-release"));
        guestLibraryNotice = null; guestBrowsePending = false; ++guestBrowseRequest;
        guestCurrentBrowse = null; guestLibraryCards.Clear();
        if (currentPage == "Home") RenderGuestHome();
    }
    private void UpdateHostBreadcrumbs()
    {
        var crumbs = new List<LibraryBreadcrumb> { new(CategoryName(guestBrowse.Category), "category", guestBrowse.Category, Separator: "") };
        if (guestBrowse.ParentId is not null)
        {
            crumbs.Add(new(guestParentTitle ?? "Show", "show", guestBrowse.Category, guestBrowse.ParentId));
            if (guestBrowse.Season is { } season) crumbs.Add(new(SeasonName(season), "season", guestBrowse.Category, guestBrowse.ParentId, Season: season));
        }
        crumbs[^1] = crumbs[^1] with { IsCurrent = true };
        LibraryBreadcrumbs.ItemsSource = LibraryTrail(crumbs);
        DetailBreadcrumbs.ItemsSource = currentPage == "Details" && selected is not null ? crumbs.Concat(new[] { new LibraryBreadcrumb(selected.Title, "media", IsCurrent: true) }).ToArray() : crumbs;
    }
    private void NavigateHostBreadcrumb(LibraryBreadcrumb crumb)
    {
        libraryCategory = crumb.Category;
        guestBrowse = new(Category: crumb.Category, ParentId: crumb.Series, Season: crumb.Season);
        librarySearch = false; ShowPage("Library"); FilterHostLibrary();
    }
    private void OpenHostCard(LibraryCard card)
    {
        if (!OwnsLibrary) return;
        if (card.Level is "series" or "season")
        {
            if (card.Level == "series") guestParentTitle = card.DisplayTitle;
            guestBrowse = guestBrowse with { ParentId = card.Level == "season" ? guestBrowse.ParentId : card.Media.Id,
                Season = card.Level == "season" ? card.Season : null, Query = "", Page = 0 };
            librarySearch = false; FilterHostLibrary();
        }
        else OpenGuestVideo(card);
    }
    private void OpenLibraryPermissions(object sender, RoutedEventArgs e) { RememberCurrentRoom(); ShowPage("Rooms"); }
    private void EndLibrarySession(object sender, RoutedEventArgs e) => room?.EndLibrarySession();
    private void SavedRoomLibraryChanged(object sender, RoutedEventArgs e)
    {
        if (updatingLibraryPermission || SavedRoomsList.SelectedItem is not SavedRoom saved || !SavedRoomLibraryBrowsing.IsEnabled) return;
        var enabled = SavedRoomLibraryBrowsing.IsChecked == true;
        library.Setting(SavedRoomSetting(saved, "libraryBrowsing"), enabled ? "true" : "false");
        // Whoever streams: everyone in the room can share their library.
        if (room?.IsConnected == true && room.Identity is { } identity && room.ServerAddress == saved.Server && identity.Room == saved.Code)
            room.ShareLibrary(enabled);
    }
}
