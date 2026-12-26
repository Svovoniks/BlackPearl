using System.Net;
using System.Net.NetworkInformation;
using System.Text;
using System.Text.Json;

namespace BlackPearl.Core;

// TV roles are bound to the saved credential. A hello or device name never grants permissions.
public sealed partial class PhoneRemoteHost
{
    private string? tvInvitation, tvInvitedBy;
    private DateTimeOffset tvExpires;
    private sealed record TvCommand(PhoneRemoteSession Sender, PhoneRemoteSession Target, long Request, long Deadline);
    private readonly Dictionary<string, TvCommand> tvPending = new();

    public bool EnrollTv(string code) => EnrollTv(code, null);

    private bool EnrollTv(string code, PhoneRemoteSession? controller)
    {
        if (!PhoneRemoteProtocol.IsHex(code, 32) || Lan?.State != "listening") return false;
        lock (gate)
        {
            // Revocation and issuing an invitation must be atomic. An invitation entered on the PC has no owner.
            if (controller != null && !Controller(controller)) return false;
            tvInvitedBy = controller?.PhoneId;
            tvInvitation = code.ToLowerInvariant();
            tvExpires = DateTimeOffset.UtcNow.AddMinutes(2);
        }
        return true;
    }

    public void AllowTvControl(string id, bool enabled)
    {
        lock (gate)
        {
            var index = phones.FindIndex(p => p.Id == id);
            if (index < 0) return;
            phones[index] = phones[index] with { ControlTv = enabled };
            options.Store.Save(phones);
            if (!enabled && tvInvitedBy == id) tvInvitation = tvInvitedBy = null;
        }
    }

    // Use the route selected by ICE, never the network label in watch or the device's advertised name.
    internal static string? HomeAddress(string? candidate, bool loopbackListener)
    {
        var fields = candidate?.Split(' ', StringSplitOptions.RemoveEmptyEntries);
        if (fields is not { Length: >= 8 } || fields[7] == "relay" || !IPAddress.TryParse(fields[4], out var ip)) return null;
        if (ip.IsIPv4MappedToIPv6) ip = ip.MapToIPv4();
        if (loopbackListener)
        {
            // Local diagnostic runs restrict signaling to loopback. Browser ICE can use any of this machine’s own interfaces.
            return IPAddress.IsLoopback(ip) || NetworkInterface.GetAllNetworkInterfaces()
                .Any(n => n.GetIPProperties().UnicastAddresses.Any(a => a.Address.Equals(ip))) ? ip.ToString() : null;
        }
        var bytes = ip.GetAddressBytes();
        if (bytes is not ([10, ..] or [192, 168, ..] or [172, >= 16 and <= 31, ..]) || bytes.Length != 4) return null;
        try
        {
            foreach (var nic in NetworkInterface.GetAllNetworkInterfaces())
            {
                if (nic.OperationalStatus != OperationalStatus.Up || nic.NetworkInterfaceType is not (NetworkInterfaceType.Ethernet or NetworkInterfaceType.Wireless80211)) continue;
                foreach (var addr in nic.GetIPProperties().UnicastAddresses)
                {
                    var local = addr.Address.GetAddressBytes();
                    if (local.Length != 4 || addr.PrefixLength == 0) continue;
                    var mask = addr.IPv4Mask.GetAddressBytes();
                    if (Enumerable.Range(0, 4).All(i => (bytes[i] & mask[i]) == (local[i] & mask[i]))) return ip.ToString();
                }
            }
        }
        catch (NetworkInformationException) { }
        return null;
    }

    private bool IsCurrentHome(PhoneRemoteSession s)
    {
        lock (gate) return s.LocalPeer != null && !s.Relayed && sessions.GetValueOrDefault(s.PhoneId) == s;
    }

    private bool AllowedTvRequest(PhoneRemoteSession s, string? type, JsonElement message)
    {
        if (!s.ViaLan || s.LocalPeer == null || s.Relayed) return false;
        if (type is "hello" or "pair" or "ping" or "pong") return true;
        if (!s.Open || !IsCurrentHome(s)) return false;
        if (type is "watch" && (!message.TryGetProperty("takeOver", out var t) || t.ValueKind == JsonValueKind.False)) return true;
        if (type is "browse" or "queues" or "progress" or "stream-stop" or "tv-state" or "tv-result" or "tv-ready") return true;
        if (type is "mark-watched" or "hide-continue" && phonesAllowEdits()) return true;
        SendMessage(s, new { type = "error", code = "not-allowed", request = RequestId(message), message = "Enable this TV action in PC settings." });
        return false;
        bool phonesAllowEdits() { lock (gate) return phones.Any(p => p.Id == s.PhoneId && p.ControlTv); }
    }

    private static long RequestId(JsonElement m) => m.TryGetProperty("request", out var n) && n.ValueKind == JsonValueKind.Number && n.TryGetInt64(out var value) ? value : 0;
    private bool Controller(PhoneRemoteSession s)
    {
        lock (gate) return !s.Television && IsCurrentHome(s) && phones.Any(p => p.Id == s.PhoneId && p.ControlTv);
    }

    private void HandleTv(PhoneRemoteSession s, string type, JsonElement message)
    {
        var request = RequestId(message);
        void Error(string reason) => SendMessage(s, new { type = "error", request, code = "tv", message = reason });
        if (s.Television)
        {
            if (type == "tv-result")
            {
                var token = Text(message, "controller") ?? "";
                PhoneRemoteSession controller;
                lock (gate)
                {
                    if (!tvPending.TryGetValue(token, out var pending) || pending.Target != s ||
                        pending.Request != request || pending.Deadline < Environment.TickCount64) return;
                    tvPending.Remove(token);
                    controller = pending.Sender;
                    if (!Controller(controller)) return;
                }
                var error = Text(message, "error");
                SendMessage(controller, new { type = error == null ? "done" : "error", request, code = "tv", message = error, target = s.Session });
            }
            if (type == "tv-state" && message.TryGetProperty("revision", out var r) && r.ValueKind == JsonValueKind.Number && r.TryGetInt64(out var revision)
                && message.TryGetProperty("state", out var state) && state.ValueKind == JsonValueKind.Object
                && Encoding.UTF8.GetByteCount(state.GetRawText()) <= 12000)
            {
                lock (gate)
                {
                    if (revision <= s.TvRevision) return;
                    s.TvRevision = revision;
                    s.TvSeen = Environment.TickCount64;
                    s.TvState = state.Clone();
                }
                OnTvState(s, message);
            }
            if (type == "tv-ready") OnTvReady(s, Text(message, "nonce"));
            return;
        }
        if (!Controller(s))
        {
            Error(s.LocalPeer == null || s.Relayed ? "Connect directly on your PC’s home network." : "Allow TV control for this phone in PC Settings → Profile.");
            return;
        }
        if (type == "tv-enroll")
        {
            if (!EnrollTv(Text(message, "code") ?? "", s)) Error("Check the TV code and the PC’s home-network listener.");
            else SendMessage(s, new { type = "done", request });
            return;
        }
        if (type == "tv-targets")
        {
            object[] targets;
            lock (gate)
            {
                var remaining = 53000;
                targets = phones.Where(p => p.Television).Take(32).Select(p =>
                {
                    var tv = Active(p.Id);
                    var state = tv?.TvState;
                    if (state != null && (remaining -= Encoding.UTF8.GetByteCount(state.Value.GetRawText())) < 0) state = null;
                    return (object)new { id = p.Id, name = p.Name, session = tv?.Session, state };
                }).ToArray();
            }
            SendMessage(s, new { type = "done", request, targets });
            return;
        }
        if (type != "tv-command") return;
        PhoneRemoteSession? target;
        lock (gate) target = Active(Text(message, "id") ?? "");
        if (target == null || target.Session != Text(message, "session")) { Error("TV disconnected. Select it again."); return; }
        var action = Text(message, "action");
        if (action is not ("play" or "toggle" or "seek" or "skip" or "previous" or "next" or "stop" or "loop" or "audio" or "subtitle" or "key" or "search")
            || Encoding.UTF8.GetByteCount(message.GetRawText()) > 4096) { Error("Unsupported TV action."); return; }
        var tokenId = PhoneRemoteProtocol.NewHex(16);
        lock (gate)
        {
            var now = Environment.TickCount64;
            foreach (var key in tvPending.Where(kv => kv.Value.Deadline <= now).Select(kv => kv.Key).ToArray())
                tvPending.Remove(key);
            if (tvPending.Count >= 128) { Error("Wait for the TV to respond."); return; }
            tvPending[tokenId] = new(s, target, request, now + 120000);
        }
        SendMessage(target, new { type = "tv-command", controller = tokenId, request, action, value = message.TryGetProperty("value", out var value) ? value : (JsonElement?)null });
    }

    private PhoneRemoteSession? Active(string id) =>
        sessions.GetValueOrDefault(id) is { Television: true, Open: true, TvState: not null } s &&
        IsCurrentHome(s) && Environment.TickCount64 - s.TvSeen < 12000 ? s : null;
}
