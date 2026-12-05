using System.IO;
using System.Windows;
using System.Windows.Threading;
using BlackPearl.Core;

namespace BlackPearl.Desktop;

// A room has no host. One member at a time holds the streaming role: their app plays its own file and keeps the room's
// playback state, and everyone else follows it. RoomClient calls that member the host (Identity.Host). The role moves to
// whoever starts a video for the room, and passes to someone else when its holder leaves.
public partial class MainWindow
{
    // Whoever is playing the video, or holds the role while nothing plays.
    private string StreamerName => room?.Snapshot?.People.FirstOrDefault(person => person.IsHost)?.Name ?? "Someone";
    private string StreamCaption(RoomClient client) => client.Identity?.Host == true ? "You're streaming" : "Streaming from " + StreamerName;
    // The member whose playback state the player follows. A different one starts its revisions over.
    private string? followedStreamer;

    // Starting a video replaces whatever someone else is playing for the room, so ask first.
    private bool ConfirmTakeOver()
    {
        if (room is not { Identity.Host: false } client || client.Snapshot is not { Media: { } playing } snapshot || snapshot.Playback?.Stop?.Reason == "ended") return true;
        return Dialogs.Confirm(this, "Play yours for the room?", $"{StreamerName} is playing {playing.Title}. Starting your video replaces it for everyone.", "Play mine", "Keep watching");
    }
    // Library and queue pages: playing something of your own in a room where someone else holds the streaming role takes
    // it over. Everything after this runs as the streamer.
    private async Task<bool> BecomeStreamer()
    {
        if (room is not { Identity.Host: false } client) return true;
        if (!client.IsConnected) { SetStatus("You're disconnected from the room. Rejoin it to play something there."); return false; }
        if (!ConfirmTakeOver()) return false;
        try { await client.BecomeHostAsync(lifetime.Token); }
        catch (IOException ex) { SetStatus(ex.Message); return false; }
        return room == client && client.Identity?.Host == true;
    }
    // Plays one of this library's videos for the room. Anyone in the room can; someone who isn't streaming takes the
    // streaming role with it.
    private async Task StartHostedVideo(MediaItem item)
    {
        var client = room!;
        var prepared = RoomClient.PrepareHostedFile(item.Path, PlaybackTitle(item));
        var previous = playingItem;
        // Set before the room answers: its new state can arrive first, and loading the video reads this.
        playingItem = item;
        try { await client.StartStreamAsync(prepared, true, ct: lifetime.Token); }
        catch { if (room == client && playingItem == item) playingItem = previous; throw; }
        // Keep the computer awake while it plays for other people.
        if (room == client) SetThreadExecutionState(0x80000003);
    }

    // The streaming role moved to this app, or away from it.
    private void OnRoleChanged(RoomClient client, bool mine)
    {
        ResetRoomPlaybackTracking();
        CancelStreamSwitch();
        // Queues shared by, or with, the previous arrangement no longer apply.
        ClearHostQueues();
        if (mine)
        {
            // Nobody else's video is loaded any more; this app's own queue and last session are the room's now.
            if (ConnectedSavedRoom is { } saved) PublishRoomSession(client, saved);
            ShareQueues();
            try { client.Send(new("queue", Data: Wire.Serialize(queue.Select(PlaybackTitle).Take(150).ToArray()))); } catch (IOException) { }
        }
        else
        {
            // Someone else's video replaces this app's. Keep where its own stopped.
            SavePlaybackPosition(handingOver: true);
            if (upNextChoice is not null) EndUpNext(false);
            playingItem = null; queuePosition = -1;
            SetThreadExecutionState(0x80000000);
        }
        // Sharing a library doesn't depend on who streams: browsing it, or someone browsing this one, carries on.
        RefreshSharedLibrary();
        RefreshPeople(); UpdateSessionControls(); RefreshSavedRooms(); RefreshVoice(); UpdateRoomPlaybackStatus();
    }
    private void ResetRoomPlaybackTracking()
    {
        target = null; appliedRevision = -1; appliedGeneration = readyGeneration = -1;
        playbackPause.Clear(); playbackIntent.Clear(); playbackRecovery.Clear();
    }

    // The room's video is gone: its streamer left, or handed the role over without a video. A handover is followed by
    // the next video within a moment, so the picture is held briefly before the player empties.
    private readonly DispatcherTimer streamEndTimer = new() { Interval = TimeSpan.FromMilliseconds(1500) };
    private void InitializeRoomStreaming() => streamEndTimer.Tick += (_, _) => { streamEndTimer.Stop(); if (room is { } client && client.Snapshot?.Media is null && loadedMedia is null) _ = Guard(() => EmptyRoomPlayer(client)); };
    private void RoomVideoEnded()
    {
        CancelStreamSwitch(); ReleaseHeldFrame();
        if (loadedMedia is null && !ready) return;
        ResetRoomPlaybackTracking();
        player?.SetPause(true);
        loadedMedia = null; ready = false; ++loadGeneration;
        mediaLoadCancellation?.Cancel(); bridge?.CancelPendingReads();
        streamEndTimer.Stop(); streamEndTimer.Start();
        UpdateSessionControls(); UpdateRoomPlaybackStatus();
    }
    private async Task EmptyRoomPlayer(RoomClient client)
    {
        await loading.WaitAsync();
        try
        {
            if (room != client || client.Snapshot?.Media is not null || loadedMedia is not null) return;
            var oldBridge = bridge; bridge = null; RefreshBufferedBar();
            oldBridge?.CancelPendingReads();
            await Task.WhenAll(StopNativePlayback(), oldBridge is null ? Task.CompletedTask : oldBridge.DisposeAsync().AsTask());
            if (room != client || client.Snapshot?.Media is not null) return;
            // What was buffered stays a while: a streamer who lost the connection starts the video again (CloseIdleBuffers).
            ResetRoomTracks();
            if (pictureInPicture) SetPictureInPicture(false, openPlayer: false);
            SetAudioPlayback(false);
            PlayerEmpty.Visibility = Visibility.Visible;
            RefreshPlayerEmpty();
            RoomHeading.Text = client.Snapshot?.Name ?? RoomHeading.Text;
            UpdateSystemMediaControls(); UpdateSessionControls(); UpdateRoomPlaybackStatus();
        }
        finally { loading.Release(); }
    }
    // What the empty player says: in a room, anyone can start something for everyone.
    private void RefreshPlayerEmpty()
    {
        if (PlayerEmptyTitle is null) return;
        var inRoom = room?.IsConnected == true;
        // A video a phone took over (PhonePlayback.cs) says where it went until anything else plays.
        var onPhone = !inRoom ? watchingOnPhone : null;
        PlayerEmptyTitle.Text = inRoom ? "Nothing is playing in this room" : onPhone is not null ? "Playing on your phone" : "Choose a video to play";
        PlayerEmptyHint.Text = inRoom ? "Pick a video from your library and choose Watch together. Everyone here watches it with you."
            : onPhone is not null ? $"{onPhone} continues on the phone. Continue on PC there brings it back here." : "";
        PlayerEmptyHint.Visibility = inRoom || onPhone is not null ? Visibility.Visible : Visibility.Collapsed;
    }

    // In a room, Library, Home and Queues show this app's own library unless the user chose someone else's in the room who
    // shares theirs, from the sidebar (LibraryPicker.cs) or, for whoever streams, from Library's banner. Each person allows
    // it per room, whether or not they stream.
    private string? browsedOwner;
    private string? StreamerId => room?.Snapshot?.People.FirstOrDefault(person => person.IsHost)?.Id;
    private bool CanBrowse(string owner) => room is { IsConnected: true } client && owner != client.Identity?.Peer && client.IsLinked(owner) && client.LibraryOf(owner)?.Browsing == true;
    private bool CanBrowseStreamerLibrary => room is { IsConnected: true, Identity.Host: false } && StreamerId is { } streamer && CanBrowse(streamer);
    private void BrowseStreamerLibrary(object sender, RoutedEventArgs e)
    {
        if (GuestLibrary) { LeaveStreamerLibrary(); return; }
        if (StreamerId is { } streamer) BrowseLibraryOf(streamer);
    }
    // Shows someone else's library in Home, Search and Library, or this app's own for null.
    private void BrowseLibraryOf(string? owner)
    {
        if (owner is null || owner == room?.Identity?.Peer) { LeaveStreamerLibrary(); return; }
        if (owner == browsedOwner && GuestLibrary) { if (currentPage is not ("Library" or "Home")) { ShowPage("Library"); FilterHostLibrary(); } return; }
        if (!CanBrowse(owner)) { RefreshSharedLibrary(); return; }
        // The one being browsed now gets its slot back before the next is asked.
        if (GuestLibrary) ReleaseHostLibrary();
        browsedOwner = owner; browsedOwnerName = null;
        selectedCards.Clear();
        guestBrowse = new(); guestLibraryNotice = null; guestCurrentBrowse = null; guestLibraryCards.Clear(); guestLibraryCache.Clear(); guestParentTitle = null;
        if (currentPage is not ("Library" or "Home")) ShowPage("Library");
        RefreshSharedLibrary(); RefreshSavedItems();
        if (currentPage == "Library") FilterHostLibrary(); else RefreshHome();
    }
    private void LeaveStreamerLibrary()
    {
        if (browsedOwner is null) { RefreshSharedLibrary(); return; }
        ReleaseHostLibrary();
        browsedOwner = null;
        guestLibraryCache.Clear(); guestCurrentBrowse = null; guestLibraryNotice = null;
        // The streamer's title has no page in this app's own library.
        if (currentPage == "Details") ShowPage("Library");
        RefreshSharedLibrary(); RefreshSavedItems();
        if (currentPage == "Library") FilterLibrary(); else if (currentPage == "Home") RefreshHome();
    }
}
