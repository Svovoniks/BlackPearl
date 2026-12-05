namespace BlackPearl.Core;

// Whether the others in a room may look through this member's library, and who is looking now. Every member has one,
// whoever holds the streaming role: browsing is between the person looking and the library's owner. One person browses
// at a time; they hold the slot until they leave the library, stop for 45 seconds, or the owner ends it or stops sharing.
// Accessed by RoomClient's single control event loop, or by HostRoomCoordinator on it.
internal sealed class LibraryShare(string owner, Func<string, string?> approvedName)
{
    public string Owner { get; } = owner;
    public bool Browsing { get; private set; }
    public LibraryBrowseActivity? Activity { get; private set; }
    private readonly Dictionary<string, (long At, int Count)> limits = [];
    // Pointer moves have their own budget, so they never use up the one artwork and other commands share.
    private readonly Dictionary<string, (long At, int Count)> pointerLimits = [];
    public void Permit(bool allowed)
    {
        Browsing = allowed;
        if (!allowed) Activity = null;
    }
    public void Release() => Activity = null;
    public bool Expire(long now)
    {
        if (Activity is null || now - Activity.UpdatedAt < 45000) return false;
        Activity = null; return true;
    }
    // Someone left the room, or is no longer admitted to it.
    public bool Forget(string id)
    {
        limits.Remove(id); pointerLimits.Remove(id);
        if (Activity?.Peer != id) return false;
        Activity = null; return true;
    }
    public bool Retain(Func<string, bool> approved) => Activity is { } activity && !approved(activity.Peer) && Forget(activity.Peer);
    public void Describe(string location, string query, long now)
    {
        if (Activity is { } activity) Activity = activity with { Location = location, Query = query, UpdatedAt = now };
    }
    public void DescribeView(LibraryBrowseView view, long now)
    {
        if (view.LoadedCount is < 0 or > 100000 || !double.IsFinite(view.ScrollFraction) || view.ScrollFraction is < 0 or > 1 ||
            view.HoveredId?.Length > 128 || view.SelectedId?.Length > 128) throw new InvalidDataException("Invalid browsing view");
        if (Activity is { } activity) Activity = activity with { View = view, UpdatedAt = now };
    }
    public bool AcceptsPointer(string sender, long now)
    {
        Expire(now);
        if (sender == Owner || approvedName(sender) is null || !Browsing || Activity?.Peer != sender) return false;
        var limit = pointerLimits.GetValueOrDefault(sender);
        limit = now - limit.At >= 1000 ? (now, 1) : (limit.At, limit.Count + 1);
        pointerLimits[sender] = limit;
        return limit.Count <= 30;
    }
    // A request from someone else in the room. False when they may not make it now.
    public bool Apply(string sender, WireMessage message, long now)
    {
        if (sender == Owner || approvedName(sender) is not { } name) return false;
        Expire(now);
        var limit = limits.GetValueOrDefault(sender);
        limit = now - limit.At >= 1000 ? (now, 1) : (limit.At, limit.Count + 1);
        limits[sender] = limit;
        if (limit.Count > 80) throw new InvalidDataException("Too many room commands");
        switch (message.Type)
        {
            case "catalog-release" when Activity is null || Activity.Peer == sender:
                Activity = null; return true;
            case "catalog-renew" when Activity?.Peer == sender:
                Activity = Activity with { UpdatedAt = now }; return true;
            case "catalog-follow" or "catalog-artwork" or "catalog-watch" or "catalog-view" or "catalog-draw" when Activity?.Peer == sender && Browsing:
                return true;
            case "catalog-browse" when Browsing:
                if (Activity is not null && Activity.Peer != sender) return false;
                Activity = Activity is { } owned ? owned with { UpdatedAt = now } : new(sender, name, "All titles", "", now); return true;
            default: return false;
        }
    }
    // Whether the others may browse, and who is browsing where. RoomClient leaves out where the browsing person scrolls
    // and points before telling the others: that is for the owner only.
    public LibraryShareInfo Info => new(Browsing, Activity);
}
