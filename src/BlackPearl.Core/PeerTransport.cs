using System.Collections.Concurrent;
using System.Threading.Channels;
using System.Buffers.Binary;
using DataChannelDotnet;
using DataChannelDotnet.Data;
using DataChannelDotnet.Impl;
using DataChannelDotnet.Bindings;

namespace BlackPearl.Core;

public interface IMediaSource
{
    SharedMedia Media { get; }
    Task<byte[]> ReadAsync(long offset, int count, CancellationToken ct);
}

public interface ILocalMediaSource : IMediaSource
{
    string LocalPath { get; }
}

public sealed class FileMediaSource : ILocalMediaSource
{
    private readonly string path;
    public string LocalPath => path;
    public SharedMedia Media { get; }
    public FileMediaSource(string path, string? title = null, string? id = null)
    {
        this.path = Path.GetFullPath(path);
        Media = new(id ?? Guid.NewGuid().ToString("N"), title ?? Path.GetFileNameWithoutExtension(path), new FileInfo(path).Length, Path.GetExtension(path));
    }
    // Streams read many small ranges, so one handle is shared while reads keep coming and closed once
    // they stop, leaving the file free to move or delete. Positional reads are safe on a shared handle.
    private readonly object handleGate = new();
    private Microsoft.Win32.SafeHandles.SafeFileHandle? handle;
    private Timer? idleClose;
    private int readers;
    private long lastRead;
    private Microsoft.Win32.SafeHandles.SafeFileHandle AcquireHandle()
    {
        lock (handleGate)
        {
            handle ??= File.OpenHandle(path, FileMode.Open, FileAccess.Read, FileShare.Read | FileShare.Delete, FileOptions.Asynchronous | FileOptions.SequentialScan);
            idleClose ??= new Timer(_ => CloseIdleHandle(), null, 5000, 5000);
            readers++;
            return handle;
        }
    }
    private void ReleaseHandle() { lock (handleGate) { readers--; lastRead = Environment.TickCount64; } }
    private void CloseIdleHandle()
    {
        lock (handleGate)
        {
            if (handle is null || readers > 0 || Environment.TickCount64 - lastRead < 10000) return;
            handle.Dispose(); handle = null; idleClose?.Dispose(); idleClose = null;
        }
    }
    public async Task<byte[]> ReadAsync(long offset, int count, CancellationToken ct)
    {
        if (offset < 0 || offset >= Media.Length || count is < 1 or > 262144) throw new InvalidDataException("Invalid media range");
        var file = AcquireHandle();
        try
        {
            var result = new byte[(int)Math.Min(count, Media.Length - offset)];
            int read = 0;
            while (read < result.Length)
            {
                int n = await RandomAccess.ReadAsync(file, result.AsMemory(read), offset + read, ct);
                if (n == 0) throw new EndOfStreamException("Source file changed while streaming");
                read += n;
            }
            return result;
        }
        finally { ReleaseHandle(); }
    }
}

internal record RangeRequest(string Id, string Media, long Offset, int Count, bool Binary = false);
internal record RangeReply(string Id, byte[]? Bytes, string? Error = null);
// The host's range queue was full; the same range can be requested again shortly.
internal sealed class PeerBusyException(string message) : IOException(message);

public sealed class PeerTransport : IDisposable
{
    public string DiagnosticId { get; } = Guid.NewGuid().ToString("N")[..8];
    private readonly RtcPeerConnection peer;
    private readonly RtcPeerConfiguration configuration;
    private RtcPeerConnection? mediaPeer;
    private IRtcDataChannel? legacyMedia;
    private readonly object mediaGate = new();
    private readonly TaskCompletionSource isolatedMediaOpened = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private bool offering;
    private volatile bool isolateMedia;
    private bool isolatedChannelAttached;
    public bool UsesIsolatedMedia => isolateMedia && isolatedMediaOpened.Task.IsCompletedSuccessfully;
    private IRtcDataChannel? channel;
    private IRtcDataChannel? controls;
    private IRtcDataChannel? catalogChannel;
    // Voice frames are useless once late, so they are never retransmitted past 400 ms
    // and never wait behind each other.
    private IRtcDataChannel? voiceChannel;
    public const string VoiceLabel = "voice-v1";
    public delegate void VoiceFrameHandler(PeerTransport transport, ReadOnlySpan<byte> frame);
    public event VoiceFrameHandler? VoiceFrame;
    public bool IsVoiceOpen => voiceChannel?.IsOpen == true && disposed == 0;
    public bool SendVoice(ReadOnlySpan<byte> frame)
    {
        var voice = voiceChannel;
        if (voice?.IsOpen != true || disposed != 0) return false;
        try { voice.Send(frame); return true; }
        catch (Exception ex) when (ex is IOException or InvalidOperationException or ObjectDisposedException) { return false; }
    }
    private readonly TaskCompletionSource catalogOpened = new(TaskCreationOptions.RunContinuationsAsynchronously);
    public Task LibraryReady => Task.WhenAll(ControlReady, catalogOpened.Task);
    private sealed class PendingRange(int count)
    {
        public TaskCompletionSource<byte[]> Completion { get; } = new(TaskCreationOptions.RunContinuationsAsynchronously);
        // The extra media connection this read went out on, or null for the main one.
        public MediaLane? Lane;
        private readonly byte[] bytes = new byte[count];
        private readonly HashSet<int> received = [];
        private int length;
        public void Frame(int offset, int total, ReadOnlySpan<byte> data)
        {
            lock (received)
            {
                if (total != bytes.Length || offset < 0 || offset % MediaStreaming.FrameBytes != 0 || data.Length != Math.Min(MediaStreaming.FrameBytes, total - offset) || offset > total - data.Length)
                    throw new InvalidDataException("Invalid media frame");
                if (!received.Add(offset)) return;
                data.CopyTo(bytes.AsSpan(offset)); length += data.Length;
                if (length == total) Completion.TrySetResult(bytes);
            }
        }
    }
    private readonly ConcurrentDictionary<string, PendingRange> pending = new();
    // A request the reader gave up on is canceled here too, so a read that is waiting, such as for video still being
    // converted, does not hold up the ones behind it.
    private readonly ConcurrentDictionary<string, CancellationTokenSource> serving = new();
    private readonly SemaphoreSlim window = new(MediaStreaming.Window);
    // Canceled HTTP seeks can leave earlier ranges queued at the host. They leave
    // the queue lazily, so only active requests count toward the busy limit.
    private const string BusyError = "Too many requests";
    // Each request is answered on the channel it came in on.
    private readonly Channel<(RangeRequest Request, IRtcDataChannel Reply)> requests = Channel.CreateBounded<(RangeRequest, IRtcDataChannel)>(MediaStreaming.Window * 16);
    // One connection's speed falls with the round trip and with lost packets: through a VPN, at about 550 ms a round
    // trip, it carried 0.63 Mbit/s while the line had far more. Where the media route leaves the local network, the
    // member who offered opens a few more media connections, and reads are spread over them and the main one.
    // A member announces how many it takes in a media-signal, which older versions ignore, so they keep one connection.
    public const int MediaLanes = 3;
    internal sealed class MediaLane(int number, RtcPeerConnection peer)
    {
        public int Number { get; } = number;
        public RtcPeerConnection Peer { get; } = peer;
        public IRtcDataChannel? Channel;
        public volatile bool Open;
        public int Active;
        public int Gone;
        public bool Relay;
    }
    private readonly ConcurrentDictionary<int, MediaLane> lanes = new();
    // Numbers of lanes that have closed: a late signal for one must not open it again.
    private readonly ConcurrentDictionary<int, byte> retiredLanes = new();
    private int remoteLanes, nextLane, laneFailures, mainActive;
    // Whether the media connection's route stays on the local network; null until it connects.
    private bool? mediaRouteLocal;
    // Checks open lanes between two transports on one machine, whose route is local.
    internal bool LanesOnLocalRoutes { get; set; }
    // Checks stand in for an older version, which never announces lanes.
    internal bool AnnounceLanes { get; set; } = true;
    internal ICollection<MediaLane> Lanes => lanes.Values;
    // Reads this member sent on a lane rather than the main media connection.
    internal int LaneReads;
    // Reads sent again after the lane they were on closed.
    internal int LaneRetries;
    public int OpenMediaLanes => lanes.Values.Count(lane => lane.Open);
    private readonly CancellationTokenSource lifetime = new();
    private readonly TaskCompletionSource opened = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private readonly TaskCompletionSource controlOpened = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private int controlClosed;
    private int mediaInterrupted;
    internal bool IsInterrupted => Volatile.Read(ref disposed) != 0 || Volatile.Read(ref controlClosed) != 0 || Volatile.Read(ref mediaInterrupted) != 0;
    private int disposed;
    public Func<string, IMediaSource?>? ResolveMedia { get; set; }
    // How long a media read waits for its answer. Checks shorten it to see a slow read handled.
    internal TimeSpan RangeTimeout { get; set; } = TimeSpan.FromSeconds(25);
    // How fast what this app reads from the other member arrives.
    public TransferMeter Received { get; } = new();
    public event Action<string, string>? Signal;
    public event Action<string>? Status;
    public event Action<WireMessage>? ControlMessage;
    public event Action? ControlClosed;
    public Task Ready => opened.Task;
    public Task ControlReady => controlOpened.Task;
    public bool IsControlOpen => controls?.IsOpen == true && disposed == 0;

    public PeerTransport(string[] iceServers, bool relayOnly = false)
    {
        PlaybackDiagnostics.Record("transport-created", new { transport = DiagnosticId, iceServers = iceServers.Length, relayOnly });
        configuration = new RtcPeerConfiguration
        {
            IceServers = TurnOverTls.Route(iceServers), MaxMessageSize = 65536, Mtu = 1200,
            TransportPolicy = relayOnly ? rtcTransportPolicy.RTC_TRANSPORT_POLICY_RELAY : rtcTransportPolicy.RTC_TRANSPORT_POLICY_ALL
        };
        try { peer = new RtcPeerConnection(configuration); }
        catch (DllNotFoundException ex) when (OperatingSystem.IsWindows()) { throw new IOException("The Windows media transport or its Visual C++ runtime is missing. Republish using build.ps1 -Publish or reinstall the complete BlackPearl package.", ex); }
        peer.OnLocalDescriptionSafe += (_, d) => { PlaybackDiagnostics.Record("signal-local", new { transport = DiagnosticId, type = "sdp" }); Signal?.Invoke("sdp", Wire.Serialize(d)); };
        peer.OnCandidateSafe += (_, c) => { PlaybackDiagnostics.Record("signal-local", new { transport = DiagnosticId, type = "ice" }); Signal?.Invoke("ice", Wire.Serialize(c)); };
        peer.OnDataChannel += (_, c) => Attach(c);
        peer.OnConnectionStateChange += (_, s) =>
        {
            PlaybackDiagnostics.Record("transport-state", new { transport = DiagnosticId, state = s.ToString(), pendingRanges = pending.Count });
            if (s == rtcState.RTC_CONNECTED && peer.TryGetSelectedCandidatePair(out var pair))
            {
                PlaybackDiagnostics.Record("transport-route", new { transport = DiagnosticId, relay = pair.LocalCandidate?.Contains("typ relay") == true || pair.RemoteCandidate?.Contains("typ relay") == true });
                Status?.Invoke(pair.LocalCandidate?.Contains("typ relay") == true || pair.RemoteCandidate?.Contains("typ relay") == true ? "Connected through relay" : "Connected directly");
            }
            else Status?.Invoke(s.ToString().Replace("RTC_", ""));
            if (s is rtcState.RTC_FAILED or rtcState.RTC_CLOSED or rtcState.RTC_DISCONNECTED)
            {
                var error = new IOException("Peer connection interrupted");
                opened.TrySetException(error);
                controlOpened.TrySetException(error);
                CloseControls();
                foreach (var p in pending.Values) p.Completion.TrySetException(error);
            }
        };
        _ = ServeAsync();
    }
    public void StartOffer()
    {
        offering = true;
        // Reliable, ordered commands have their own SCTP stream and never enter
        // the media range request queue.
        Attach(peer.CreateDataChannel(new RtcCreateDataChannelArgs { Label = "watchroom-control-v2" }));
        // Ranges are identified independently. Reliable unordered delivery avoids
        // holding later bytes behind retransmission of an earlier range.
        Attach(peer.CreateDataChannel(new RtcCreateDataChannelArgs { Label = "media", Unordered = true }));
        // Frames older than the deepest prebuffer plus a little are useless, so they are never retransmitted past that.
        Attach(peer.CreateDataChannel(new RtcCreateDataChannelArgs { Label = VoiceLabel, Unordered = true, Unreliable = true, MaxPacketLifetime = 400 }));
        // Library pages and shared queues have their own stream, so they never delay room controls.
        Attach(peer.CreateDataChannel(new RtcCreateDataChannelArgs { Label = "room-catalog-v1" }));
    }
    private void IsolateMedia()
    {
        lock (mediaGate)
        {
            if (mediaPeer is not null) return;
            isolateMedia = true;
            mediaPeer = new RtcPeerConnection(configuration);
            mediaPeer.OnLocalDescriptionSafe += (_, description) => controls!.Send(Wire.Serialize(new WireMessage("media-signal", Text: "sdp", Data: Wire.Serialize(description))));
            mediaPeer.OnCandidateSafe += (_, candidate) => controls!.Send(Wire.Serialize(new WireMessage("media-signal", Text: "ice", Data: Wire.Serialize(candidate))));
            mediaPeer.OnDataChannel += (_, data) => Attach(data);
            mediaPeer.OnConnectionStateChange += (_, state) =>
            {
                PlaybackDiagnostics.Record("media-transport-state", new { transport = DiagnosticId, state = state.ToString() });
                if (state == rtcState.RTC_CONNECTED && mediaPeer.TryGetSelectedCandidatePair(out var route))
                {
                    PlaybackDiagnostics.Record("media-transport-route", new { transport = DiagnosticId, relay = route.LocalCandidate?.Contains("typ relay") == true || route.RemoteCandidate?.Contains("typ relay") == true });
                    mediaRouteLocal = route.LocalCandidate?.Contains("typ host") == true && route.RemoteCandidate?.Contains("typ host") == true;
                    OpenLanes();
                }
                if (state is rtcState.RTC_FAILED or rtcState.RTC_CLOSED or rtcState.RTC_DISCONNECTED)
                {
                    Interlocked.Exchange(ref mediaInterrupted, 1);
                    var error = new IOException("Media connection interrupted");
                    isolatedMediaOpened.TrySetException(error);
                    foreach (var range in pending.Values) range.Completion.TrySetException(error);
                    CloseControls();
                }
            };
            if (offering) Attach(mediaPeer.CreateDataChannel(new RtcCreateDataChannelArgs { Label = "media-v2", Unordered = true }));
            PlaybackDiagnostics.Record("media-transport-isolated", new { transport = DiagnosticId });
        }
    }
    public void ReceiveSignal(string type, string data)
    {
        PlaybackDiagnostics.Record("signal-received", new { transport = DiagnosticId, type });
        if (type == "sdp") peer.SetRemoteDescription(Wire.Read<RtcDescription>(data));
        else if (type == "ice") peer.AddRemoteCandidate(Wire.Read<RtcCandidate>(data));
    }
    private void Attach(IRtcDataChannel data)
    {
        // Read the label once: the close callback runs on a native thread while Dispose holds the channel's
        // lock on another, and asking the channel for its label from inside the callback deadlocks them.
        var label = data.Label;
        PlaybackDiagnostics.Record("channel-created", new { transport = DiagnosticId, label });
        data.OnOpen += _ => PlaybackDiagnostics.Record("channel-open", new { transport = DiagnosticId, label });
        data.OnClose += _ => PlaybackDiagnostics.Record("channel-closed", new { transport = DiagnosticId, label });
        if (label == "room-catalog-v1")
        {
            if (catalogChannel is not null) { data.Dispose(); return; }
            catalogChannel = data;
            data.OnOpen += _ => catalogOpened.TrySetResult();
            if (data.IsOpen) catalogOpened.TrySetResult();
            data.OnTextReceivedSafe += (_, text) =>
            {
                try { if (System.Text.Encoding.UTF8.GetByteCount(text.Text) <= 60000) ControlMessage?.Invoke(Wire.Read<WireMessage>(text.Text)); }
                catch (Exception ex) { Status?.Invoke("Invalid library message: " + ex.GetType().Name); }
            };
            return;
        }
        if (label == "watchroom-control-v2") { AttachControls(data); return; }
        if (label == VoiceLabel)
        {
            if (voiceChannel is not null) { data.Dispose(); return; }
            voiceChannel = data;
            // A closed voice channel only silences voice; playback and controls continue.
            data.OnBinaryReceivedSafe += (_, frame) =>
            {
                if (disposed != 0) return;
                try { VoiceFrame?.Invoke(this, frame.Data); }
                catch (Exception ex) { PlaybackDiagnostics.Record("voice-frame-rejected", new { transport = DiagnosticId, error = ex.GetType().Name }); }
            };
            return;
        }
        Action markOpen;
        if (label == "media-v2")
        {
            if (isolatedChannelAttached) { data.Dispose(); return; }
            isolatedChannelAttached = true;
            legacyMedia = channel; channel = data;
            markOpen = () => { isolatedMediaOpened.TrySetResult(); opened.TrySetResult(); OpenLanes(); };
        }
        else
        {
            if (label != "media" || channel is not null) { data.Dispose(); return; }
            channel = data;
            markOpen = () => opened.TrySetResult();
        }
        data.OnClose += _ =>
        {
            // A replaced legacy channel is no longer the active media path.
            if (channel != data) return;
            Interlocked.Exchange(ref mediaInterrupted, 1);
            foreach (var p in pending.Values) p.Completion.TrySetException(new IOException("Media channel closed"));
            CloseControls();
        };
        AttachMedia(data);
        // A remote channel can already be open when attached. Install receive
        // callbacks before releasing readers or they can lose their first reply.
        data.OnOpen += _ => markOpen();
        if (data.IsOpen) markOpen();
    }
    // Reads and their answers, the same on the main media channel and on each lane.
    private void AttachMedia(IRtcDataChannel data)
    {
        data.OnBinaryReceivedSafe += (_, frame) =>
        {
            try
            {
                if (frame.Data.Length is < 25 or > MediaStreaming.FrameBytes + 24) throw new InvalidDataException("Invalid media frame size");
                var id = new Guid(frame.Data[..16]).ToString("N");
                if (pending.TryGetValue(id, out var range)) range.Frame(BinaryPrimitives.ReadInt32LittleEndian(frame.Data[16..]), BinaryPrimitives.ReadInt32LittleEndian(frame.Data[20..]), frame.Data[24..]);
            }
            catch (Exception ex) { PlaybackDiagnostics.Record("media-frame-rejected", new { transport = DiagnosticId, error = ex.GetType().Name }); }
        };
        data.OnTextReceivedSafe += (sender, text) =>
        {
            try
            {
                if (text.Text.Length > 65536) return;
                var message = Wire.Read<WireMessage>(text.Text);
                if (message.Type == "read")
                {
                    var req = Wire.Read<RangeRequest>(message.Data!);
                    if (req.Count is < 1 or > 32768 || req.Offset < 0 || !Guid.TryParseExact(req.Id, "N", out _)) throw new InvalidDataException("Invalid media range");
                    if (serving.Count >= MediaStreaming.Window * 4) { SendReply(new(req.Id, null, BusyError), data); return; }
                    var cancellation = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
                    if (!serving.TryAdd(req.Id, cancellation)) { cancellation.Dispose(); return; }
                    if (!requests.Writer.TryWrite((req, data))) { serving.TryRemove(req.Id, out _); cancellation.Dispose(); SendReply(new(req.Id, null, BusyError), data); }
                }
                else if (message.Type == "cancel-read")
                {
                    // The serving loop disposes it once the read has ended.
                    if (serving.TryRemove(message.Data ?? "", out var canceled)) try { canceled.Cancel(); } catch (ObjectDisposedException) { }
                }
                else if (message.Type == "bytes")
                {
                    var reply = Wire.Read<RangeReply>(message.Data!);
                    if (pending.TryGetValue(reply.Id, out var waiter))
                    {
                        if (reply.Error is not null) waiter.Completion.TrySetException(reply.Error == BusyError ? new PeerBusyException(reply.Error) : new IOException(reply.Error));
                        else waiter.Completion.TrySetResult(reply.Bytes ?? []);
                    }
                }
            }
            catch (Exception ex) { Status?.Invoke("Invalid peer message: " + ex.GetType().Name); }
        };
    }
    private void AttachControls(IRtcDataChannel data)
    {
        if (controls is not null) { data.Dispose(); return; }
        controls = data;
        void ControlOpen()
        {
            data.Send(Wire.Serialize(new WireMessage("media-upgrade", Number: 2)));
            if (AnnounceLanes) data.Send(Wire.Serialize(new WireMessage("media-signal", Text: "lanes", Number: MediaLanes)));
            controlOpened.TrySetResult();
        }
        data.OnClose += _ => CloseControls();
        data.OnTextReceivedSafe += (_, text) =>
        {
            try
            {
                if (text.Text.Length > 65536) { PlaybackDiagnostics.Record("control-rejected", new { transport = DiagnosticId, reason = "oversized" }); CloseControls(); return; }
                var message = Wire.Read<WireMessage>(text.Text);
                if (message.Type == "media-upgrade" && message.Number == 2) { IsolateMedia(); return; }
                if (message.Type == "media-signal" && message.Text is "lanes" or "lane-sdp" or "lane-ice")
                {
                    LaneSignal(message);
                    return;
                }
                if (message.Type == "media-signal")
                {
                    IsolateMedia();
                    if (message.Text == "sdp") mediaPeer!.SetRemoteDescription(Wire.Read<RtcDescription>(message.Data!));
                    else if (message.Text == "ice") mediaPeer!.AddRemoteCandidate(Wire.Read<RtcCandidate>(message.Data!));
                    return;
                }
                ControlMessage?.Invoke(message);
            }
            catch (Exception ex) { PlaybackDiagnostics.Record("control-rejected", new { transport = DiagnosticId, error = ex.GetType().Name }); Status?.Invoke("Invalid control message: " + ex.GetType().Name); CloseControls(); }
        };
        data.OnOpen += _ => ControlOpen();
        if (data.IsOpen) ControlOpen();
    }
    private void CloseControls()
    {
        controlOpened.TrySetException(new IOException("Room control channel closed"));
        if (disposed == 0 && Interlocked.Exchange(ref controlClosed, 1) == 0) ControlClosed?.Invoke();
    }
    public void SendControl(WireMessage message, string? serialized = null)
    {
        if (!IsControlOpen) throw new IOException("Room controls are not connected. Rejoin the room.");
        var text = serialized ?? Wire.Serialize(message);
        if (System.Text.Encoding.UTF8.GetByteCount(text) > 65536) throw new InvalidDataException("Room control message is too large");
        try
        {
            if (message.Type is "library-item" or "library-page-end")
            {
                if (catalogChannel?.IsOpen != true) throw new IOException("The library connection is not open");
                catalogChannel.Send(text);
            }
            else controls!.Send(text);
        }
        // The peer can close the channel between the open check and the send, and this transport can be disposed there
        // from another thread, which makes the channel throw ObjectDisposedException. Callers handle either as a lost
        // connection. The library's exception types are internal, so they are recognised by namespace.
        catch (Exception ex) when (ex is ObjectDisposedException || ex.GetType().Namespace == "DataChannelDotnet.Exceptions")
        { throw new IOException("Room controls closed while sending. Rejoin the room.", ex); }
    }
    private static void SendReply(RangeReply reply, IRtcDataChannel to) => to.Send(Wire.Serialize(new WireMessage("bytes", Data: Wire.Serialize(reply))));
    private async Task ServeAsync()
    {
        try
        {
            // Read a few queued ranges at once so disk latency overlaps with sending. Each reply goes out as its read ends:
            // a converted stream's piece still converting answers only after a few seconds, and replies sent in request
            // order held the file's reads behind it, which starved the file a viewer was watching while it changed quality.
            var reading = new List<(RangeRequest Request, IRtcDataChannel Reply, CancellationTokenSource? Cancellation, Task<byte[]?> Bytes)>();
            Task<bool>? more = null;
            async Task<byte[]?> Read(RangeRequest request, CancellationTokenSource? cancellation)
            {
                if (cancellation is null) return null;
                if (request.Count is < 1 or > 32768) throw new InvalidDataException();
                var source = ResolveMedia?.Invoke(request.Media) ?? throw new UnauthorizedAccessException();
                return await source.ReadAsync(request.Offset, request.Count, cancellation.Token);
            }
            while (true)
            {
                while (reading.Count < 4 && requests.Reader.TryRead(out var queued))
                {
                    // A read from a lane that has closed since is sent again on another connection; nobody waits for this one.
                    if (!queued.Reply.IsOpen)
                    {
                        if (serving.TryRemove(queued.Request.Id, out var dropped)) dropped.Dispose();
                        continue;
                    }
                    var active = serving.GetValueOrDefault(queued.Request.Id);
                    reading.Add((queued.Request, queued.Reply, active, Read(queued.Request, active)));
                }
                if (reading.Count == 0)
                {
                    var wait = more ?? requests.Reader.WaitToReadAsync(lifetime.Token).AsTask(); more = null;
                    if (!await wait) break;
                    continue;
                }
                // A request that arrives while all reads in hand are slow is taken up too.
                if (reading.Count < 4) more ??= requests.Reader.WaitToReadAsync(lifetime.Token).AsTask();
                var waits = reading.Select(r => (Task)r.Bytes);
                var ended = await Task.WhenAny(reading.Count < 4 ? waits.Append(more!) : waits);
                if (ended == more)
                {
                    more = null;
                    if (!await (Task<bool>)ended) break;
                    continue;
                }
                var at = reading.FindIndex(r => r.Bytes == ended);
                var (request, reply, cancellation, read) = reading[at];
                reading.RemoveAt(at);
                if (!serving.ContainsKey(request.Id))
                {
                    _ = read.ContinueWith((t, state) => { _ = t.Exception; (state as IDisposable)?.Dispose(); }, cancellation, TaskScheduler.Default);
                    continue;
                }
                try
                {
                    if (await read is not { } bytes) continue;
                    if (bytes.Length != request.Count) throw new IOException("Incomplete source range");
                    if (request.Binary)
                    {
                        var frame = new byte[MediaStreaming.FrameBytes + 24];
                        Guid.ParseExact(request.Id, "N").TryWriteBytes(frame);
                        BinaryPrimitives.WriteInt32LittleEndian(frame.AsSpan(20), bytes.Length);
                        for (var offset = 0; offset < bytes.Length && serving.ContainsKey(request.Id); offset += MediaStreaming.FrameBytes)
                        {
                            var count = Math.Min(MediaStreaming.FrameBytes, bytes.Length - offset);
                            BinaryPrimitives.WriteInt32LittleEndian(frame.AsSpan(16), offset);
                            bytes.AsSpan(offset, count).CopyTo(frame.AsSpan(24));
                            reply.Send(frame.AsSpan(0, count + 24));
                        }
                    }
                    else SendReply(new(request.Id, bytes), reply);
                }
                // The reader gave up on this range while it was being read.
                catch (OperationCanceledException) when (!lifetime.IsCancellationRequested && cancellation?.IsCancellationRequested == true) { }
                // The range is not available yet, as with video still being converted: the reader asks again.
                catch (PeerBusyException) when (!lifetime.IsCancellationRequested) { try { SendReply(new(request.Id, null, BusyError), reply); } catch { } }
                catch (Exception ex) when (!lifetime.IsCancellationRequested)
                {
                    PlaybackDiagnostics.Record("host-range-failed", new { transport = DiagnosticId, offset = request.Offset, count = request.Count, error = ex.GetType().Name });
                    try { SendReply(new(request.Id, null, "Media unavailable or not authorized"), reply); } catch { }
                }
                finally { serving.TryRemove(request.Id, out _); cancellation?.Dispose(); }
            }
        }
        // Disposal closes the channels while a range may still be sending.
        catch (Exception ex) when (ex is OperationCanceledException or ObjectDisposedException || lifetime.IsCancellationRequested) { }
    }
    public async Task<byte[]> ReadAsync(string media, long offset, int count, CancellationToken ct)
    {
        if (count is < 1 or > 32768 || offset < 0) throw new InvalidDataException("Invalid media range");
        await Ready.WaitAsync(TimeSpan.FromSeconds(30), ct);
        if (isolateMedia) await isolatedMediaOpened.Task.WaitAsync(TimeSpan.FromSeconds(30), ct);
        await window.WaitAsync(ct);
        try
        {
            // A read on a lane that closes goes out again on another connection.
            for (var attempt = 0; ; attempt++)
            {
                try { return await ReadOnce(media, offset, count, ct); }
                catch (LaneClosedException) when (attempt < MediaLanes && !IsInterrupted && !ct.IsCancellationRequested) { Interlocked.Increment(ref LaneRetries); }
            }
        }
        finally { window.Release(); }
    }
    private sealed class LaneClosedException() : IOException("Media lane closed");
    private async Task<byte[]> ReadOnce(string media, long offset, int count, CancellationToken ct)
    {
        var id = Guid.NewGuid().ToString("N");
        var range = new PendingRange(count);
        var lane = PickLane();
        var to = lane?.Channel ?? channel!;
        range.Lane = lane;
        pending[id] = range; Received.Started();
        if (lane is null) Interlocked.Increment(ref mainActive); else { Interlocked.Increment(ref lane.Active); Interlocked.Increment(ref LaneReads); }
        // The lane can close between the pick and registering the read.
        if (lane is not null && Volatile.Read(ref lane.Gone) != 0) range.Completion.TrySetException(new LaneClosedException());
        try
        {
            // Old hosts ignore this optional field and return their JSON reply.
            try { to.Send(Wire.Serialize(new WireMessage("read", Data: Wire.Serialize(new RangeRequest(id, media, offset, count, Binary: true))))); }
            catch (Exception) when (lane is not null) { CloseLane(lane, "send failed"); throw new LaneClosedException(); }
            var bytes = await range.Completion.Task.WaitAsync(RangeTimeout, ct);
            if (bytes.Length != count) throw new IOException("Incomplete peer range");
            return bytes;
        }
        catch (Exception ex)
        {
            PlaybackDiagnostics.Record("peer-range-failed", new { transport = DiagnosticId, offset, count, lane = lane?.Number ?? 0, error = ex.GetType().Name });
            throw;
        }
        finally
        {
            pending.TryRemove(id, out _);
            if (lane is null) Interlocked.Decrement(ref mainActive); else Interlocked.Decrement(ref lane.Active);
            Received.Finished(range.Completion.Task.IsCompletedSuccessfully ? count : 0);
            if (!range.Completion.Task.IsCompleted && to.IsOpen)
                try { to.Send(Wire.Serialize(new WireMessage("cancel-read", Data: id))); } catch { }
        }
    }
    // The connection with the fewest reads on their way; the main one while no lane is open.
    private MediaLane? PickLane()
    {
        MediaLane? best = null; var fewest = Volatile.Read(ref mainActive);
        foreach (var lane in lanes.Values)
            if (lane.Open && Volatile.Read(ref lane.Gone) == 0 && Volatile.Read(ref lane.Active) < fewest) { best = lane; fewest = Volatile.Read(ref lane.Active); }
        return best;
    }
    private void LaneSignal(WireMessage message)
    {
        if (message.Text == "lanes")
        {
            Volatile.Write(ref remoteLanes, (int)Math.Clamp(message.Number, 0, MediaLanes));
            OpenLanes();
            return;
        }
        var number = (int)message.Number;
        if (number < 1 || disposed != 0 || retiredLanes.ContainsKey(number)) return;
        var lane = lanes.GetValueOrDefault(number);
        if (lane is null)
        {
            // Only the member who offered starts a lane. The other never holds more than it said it takes, with room
            // for ones being replaced.
            if (offering || message.Text != "lane-sdp" || lanes.Count >= MediaLanes * 2) return;
            lane = CreateLane(number);
        }
        try
        {
            if (message.Text == "lane-sdp") lane.Peer.SetRemoteDescription(Wire.Read<RtcDescription>(message.Data!));
            else lane.Peer.AddRemoteCandidate(Wire.Read<RtcCandidate>(message.Data!));
        }
        // A bad lane signal costs only that lane.
        catch (Exception ex)
        {
            PlaybackDiagnostics.Record("media-lane-rejected", new { transport = DiagnosticId, lane = number, error = ex.GetType().Name });
            CloseLane(lane, "signal rejected");
        }
    }
    // The member who offered opens lanes once the other has said it takes them and the media route is known to leave
    // the local network, where one connection is plenty.
    private void OpenLanes()
    {
        if (!offering || disposed != 0 || IsInterrupted || !UsesIsolatedMedia) return;
        if (mediaRouteLocal is not { } local || local && !LanesOnLocalRoutes) return;
        var wanted = Volatile.Read(ref remoteLanes);
        lock (mediaGate)
            while (lanes.Count < wanted) CreateLane(Interlocked.Increment(ref nextLane));
    }
    private MediaLane CreateLane(int number)
    {
        lock (mediaGate)
        {
            if (lanes.TryGetValue(number, out var existing)) return existing;
            var peer = new RtcPeerConnection(configuration);
            var lane = new MediaLane(number, peer);
            lanes[number] = lane;
            peer.OnLocalDescriptionSafe += (_, description) => SendLaneSignal(lane, "lane-sdp", Wire.Serialize(description));
            peer.OnCandidateSafe += (_, candidate) => SendLaneSignal(lane, "lane-ice", Wire.Serialize(candidate));
            peer.OnDataChannel += (_, data) => AttachLane(lane, data);
            peer.OnConnectionStateChange += (_, state) =>
            {
                if (state == rtcState.RTC_CONNECTED && peer.TryGetSelectedCandidatePair(out var route))
                    lane.Relay = route.LocalCandidate?.Contains("typ relay") == true || route.RemoteCandidate?.Contains("typ relay") == true;
                if (state is rtcState.RTC_FAILED or rtcState.RTC_CLOSED or rtcState.RTC_DISCONNECTED) CloseLane(lane, state.ToString());
            };
            if (offering) AttachLane(lane, peer.CreateDataChannel(new RtcCreateDataChannelArgs { Label = "media-lane", Unordered = true }));
            PlaybackDiagnostics.Record("media-lane-created", new { transport = DiagnosticId, lane = number });
            return lane;
        }
    }
    private void SendLaneSignal(MediaLane lane, string type, string data)
    {
        try { if (IsControlOpen) controls!.Send(Wire.Serialize(new WireMessage("media-signal", Text: type, Number: lane.Number, Data: data))); }
        catch (Exception ex) when (ex is ObjectDisposedException or IOException or InvalidOperationException || ex.GetType().Namespace == "DataChannelDotnet.Exceptions") { }
    }
    private void AttachLane(MediaLane lane, IRtcDataChannel data)
    {
        if (data.Label != "media-lane" || lane.Channel is not null || Volatile.Read(ref lane.Gone) != 0) { data.Dispose(); return; }
        lane.Channel = data;
        AttachMedia(data);
        void Opened()
        {
            if (lane.Open || Volatile.Read(ref lane.Gone) != 0) return;
            lane.Open = true; Interlocked.Exchange(ref laneFailures, 0);
            PlaybackDiagnostics.Record("media-lane-open", new { transport = DiagnosticId, lane = lane.Number, relay = lane.Relay });
        }
        data.OnClose += _ => CloseLane(lane, "channel closed");
        data.OnOpen += _ => Opened();
        if (data.IsOpen) Opened();
    }
    internal void CloseLane(MediaLane lane, string reason)
    {
        if (Interlocked.Exchange(ref lane.Gone, 1) != 0) return;
        var wasOpen = lane.Open;
        lane.Open = false;
        retiredLanes.TryAdd(lane.Number, 0);
        lanes.TryRemove(new KeyValuePair<int, MediaLane>(lane.Number, lane));
        foreach (var range in pending.Values) if (range.Lane == lane) range.Completion.TrySetException(new LaneClosedException());
        if (disposed == 0) PlaybackDiagnostics.Record("media-lane-closed", new { transport = DiagnosticId, lane = lane.Number, reason, wasOpen });
        // Closing runs on the lane's own native callback thread, which disposing it from there would wait for.
        _ = Task.Run(() =>
        {
            try { lane.Channel?.Dispose(); } catch { }
            try { lane.Peer.Dispose(); } catch { }
        });
        // The member who offered opens a replacement later, waiting longer after each lane that never opened.
        if (!offering || disposed != 0 || IsInterrupted) return;
        var failures = wasOpen ? 0 : Interlocked.Increment(ref laneFailures);
        var delay = TimeSpan.FromSeconds(Math.Min(120, 5 * Math.Pow(2, Math.Min(failures, 5))));
        _ = Task.Delay(delay, lifetime.Token).ContinueWith(_ => OpenLanes(), CancellationToken.None, TaskContinuationOptions.OnlyOnRanToCompletion, TaskScheduler.Default);
    }
    public void Dispose()
    {
        if (Interlocked.Exchange(ref disposed, 1) != 0) return;
        lifetime.Cancel(); requests.Writer.TryComplete();
        foreach (var p in pending.Values) p.Completion.TrySetException(new IOException("Peer disposed"));
        opened.TrySetCanceled();
        controlOpened.TrySetCanceled();
        catalogOpened.TrySetCanceled();
        isolatedMediaOpened.TrySetCanceled();
        try { legacyMedia?.Dispose(); } catch { }
        foreach (var lane in lanes.Values) CloseLane(lane, "disposed");
        try { mediaPeer?.Dispose(); } catch { }
        try { catalogChannel?.Dispose(); } catch (Exception ex) { System.Diagnostics.Trace.TraceWarning("Catalog cleanup: {0}", ex.Message); }
        try { voiceChannel?.Dispose(); } catch (Exception ex) { System.Diagnostics.Trace.TraceWarning("Voice cleanup: {0}", ex.Message); }
        // A remotely closed native channel can reject disposal. Cleanup of one
        // departed peer must still release its connection and preserve the room.
        try { channel?.Dispose(); } catch (Exception ex) { System.Diagnostics.Trace.TraceWarning("Channel cleanup: {0}", ex.Message); }
        try { controls?.Dispose(); } catch (Exception ex) { System.Diagnostics.Trace.TraceWarning("Control cleanup: {0}", ex.Message); }
        try { peer.Dispose(); } catch (Exception ex) { System.Diagnostics.Trace.TraceWarning("Peer cleanup: {0}", ex.Message); }
    }
}

public sealed class RemoteMediaSource : IMediaSource
{
    private readonly Func<long, int, CancellationToken, Task<byte[]>> read;
    public SharedMedia Media { get; }
    public RemoteMediaSource(PeerTransport peer, SharedMedia media) : this(media, (offset, count, ct) => peer.ReadAsync(media.Id, offset, count, ct)) { }
    internal RemoteMediaSource(SharedMedia media, Func<long, int, CancellationToken, Task<byte[]>> read)
    { Media = media; this.read = read; }
    public Task<byte[]> ReadAsync(long offset, int count, CancellationToken ct) => read(offset, count, ct);
}
