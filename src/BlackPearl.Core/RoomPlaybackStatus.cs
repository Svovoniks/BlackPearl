namespace BlackPearl.Core;

// Why the room's video is not playing. Waiting marks a pause that ends on its own, such as someone buffering or a
// reconnection; the others last until someone presses play. Peer and Name are whoever paused or stopped it.
public sealed record RoomPlaybackExplanation(string Text, bool Waiting, string? Reason = null, string? Peer = null, string? Name = null);

public static class RoomPlaybackStatus
{
    // Read the current readiness list so additional stalls and recoveries update
    // the explanation even when the paused playback revision stays the same.
    public static string? Describe(RoomSnapshot? snapshot, bool reconnecting = false) => Explain(snapshot, reconnecting)?.Text;

    public static RoomPlaybackExplanation? Explain(RoomSnapshot? snapshot, bool reconnecting = false)
    {
        if (reconnecting) return new("Connection interrupted · Reconnecting…", true, "reconnecting");
        if (snapshot?.Media is null || snapshot.Playback is not { Playing: false } state) return null;
        if (state.WantsPlayback || state.Stop?.Reason == "buffering")
        {
            var names = snapshot.People.Where(p => p.Approved && !p.Ready).Select(p => p.Name).ToArray();
            return new(names.Length > 0 ? "Waiting for " + string.Join(", ", names) + " to buffer · Playback resumes automatically"
                : "Waiting for playback to resume…", true, "buffering");
        }
        var stop = state.Stop;
        return stop?.Reason switch
        {
            "loading" => snapshot.People.Any(p => p.Approved && !p.Ready) ? new("Loading video…", true, "loading") : new("Ready to play", false, "ready"),
            "stopped" => Actor("Stopped", stop),
            "ended" => new("Video ended", false, "ended"),
            "paused" => Actor("Paused", stop),
            _ => new("Playback paused", false, "paused")
        };
    }

    // Whoever asked the room to play when playback starts again after a pause, stop, or the end of the video.
    // A buffering wait that ends on its own, and a seek while playing, name nobody.
    public static PlaybackActor? Resumer(PlaybackState? before, PlaybackState now) =>
        before is { WantsPlayback: false } && before.MediaId == now.MediaId && now.WantsPlayback ? now.StartedBy : null;

    private static RoomPlaybackExplanation Actor(string action, PlaybackStop stop) => new(
        string.IsNullOrWhiteSpace(stop.Name) ? action : action + " by " + stop.Name, false, stop.Reason, stop.Peer, stop.Name);
}
