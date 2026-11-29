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
    private readonly Channel<RangeRequest> requests = Channel.CreateBounded<RangeRequest>(MediaStreaming.Window * 16);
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
            IceServers = iceServers, MaxMessageSize = 65536, Mtu = 1200,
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
                    PlaybackDiagnostics.Record("media-transport-route", new { transport = DiagnosticId, relay = route.LocalCandidate?.Contains("typ relay") == true || route.RemoteCandidate?.Contains("typ relay") == true });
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
            markOpen = () => { isolatedMediaOpened.TrySetResult(); opened.TrySetResult(); };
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
                    if (serving.Count >= MediaStreaming.Window * 4) { SendReply(new(req.Id, null, BusyError)); return; }
                    var cancellation = CancellationTokenSource.CreateLinkedTokenSource(lifetime.Token);
                    if (!serving.TryAdd(req.Id, cancellation)) { cancellation.Dispose(); return; }
                    if (!requests.Writer.TryWrite(req)) { serving.TryRemove(req.Id, out _); cancellation.Dispose(); SendReply(new(req.Id, null, BusyError)); }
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
        // A remote channel can already be open when attached. Install receive
        // callbacks before releasing readers or they can lose their first reply.
        data.OnOpen += _ => markOpen();
        if (data.IsOpen) markOpen();
    }
    private void AttachControls(IRtcDataChannel data)
    {
        if (controls is not null) { data.Dispose(); return; }
        controls = data;
        void ControlOpen()
        {
            data.Send(Wire.Serialize(new WireMessage("media-upgrade", Number: 2)));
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
    private void SendReply(RangeReply reply) => channel?.Send(Wire.Serialize(new WireMessage("bytes", Data: Wire.Serialize(reply))));
    private async Task ServeAsync()
    {
        try
        {
            // Read a few queued ranges at once so disk latency overlaps with sending. Each reply goes out as its read ends:
            // a converted stream's piece still converting answers only after a few seconds, and replies sent in request
            // order held the file's reads behind it, which starved the file a viewer was watching while it changed quality.
            var reading = new List<(RangeRequest Request, CancellationTokenSource? Cancellation, Task<byte[]?> Bytes)>();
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
                    var active = serving.GetValueOrDefault(queued.Id);
                    reading.Add((queued, active, Read(queued, active)));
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
                var (request, cancellation, read) = reading[at];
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
                            channel!.Send(frame.AsSpan(0, count + 24));
                        }
                    }
                    else SendReply(new(request.Id, bytes));
                }
                // The reader gave up on this range while it was being read.
                catch (OperationCanceledException) when (!lifetime.IsCancellationRequested && cancellation?.IsCancellationRequested == true) { }
                // The range is not available yet, as with video still being converted: the reader asks again.
                catch (PeerBusyException) when (!lifetime.IsCancellationRequested) { try { SendReply(new(request.Id, null, BusyError)); } catch { } }
                catch (Exception ex) when (!lifetime.IsCancellationRequested)
                {
                    PlaybackDiagnostics.Record("host-range-failed", new { transport = DiagnosticId, offset = request.Offset, count = request.Count, error = ex.GetType().Name });
                    try { SendReply(new(request.Id, null, "Media unavailable or not authorized")); } catch { }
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
        var id = Guid.NewGuid().ToString("N");
        var range = new PendingRange(count);
        pending[id] = range; Received.Started();
        try
        {
            // Old hosts ignore this optional field and return their JSON reply.
            channel!.Send(Wire.Serialize(new WireMessage("read", Data: Wire.Serialize(new RangeRequest(id, media, offset, count, Binary: true)))));
            var bytes = await range.Completion.Task.WaitAsync(RangeTimeout, ct);
            if (bytes.Length != count) throw new IOException("Incomplete peer range");
            return bytes;
        }
        catch (Exception ex)
        {
            PlaybackDiagnostics.Record("peer-range-failed", new { transport = DiagnosticId, offset, count, error = ex.GetType().Name });
            throw;
        }
        finally
        {
            pending.TryRemove(id, out _); window.Release();
            Received.Finished(range.Completion.Task.IsCompletedSuccessfully ? count : 0);
            if (!range.Completion.Task.IsCompleted && channel?.IsOpen == true)
                try { channel.Send(Wire.Serialize(new WireMessage("cancel-read", Data: id))); } catch { }
        }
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
