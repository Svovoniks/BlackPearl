using System.Net;
using System.Net.NetworkInformation;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using TizenSdb.SdbClient;

namespace BlackPearl.Core;

public sealed record TvDeviceInfo(string Address, string DeviceId);
public sealed record TvLocalSettings(string Address, string DeviceId, string Author, bool Automatic);
public sealed record TvUpdateView(string? Version, string? Available, bool Automatic, bool Local);

public static class TvSetup
{
    // This is the public release key pinned when BlackPearl is built. It is
    // independent of Samsung's per-household author and distributor keys.
    internal const string Publisher = """
    -----BEGIN PUBLIC KEY-----
    MIIBojANBgkqhkiG9w0BAQEFAAOCAY8AMIIBigKCAYEA8KCKQwY7Qsn/uajiMTKb
    a0sw+aTedMYf6QZE++gP85jyde+/WfwLudLvRYj/ULqyMQbr5316KNd1xVTerssl
    Mhh9+5ge2Ouqh/yltf8aDlO0FnveAWtLq91UGqQC0+s/1/PvLb03XzFzCitwTBSJ
    zF2/LkqNhO0B8/LS2P7SZHXsYuNA7m22QQseyVvDQwOMuUm8WJcgJfYUIGAxfgPa
    Un4fwkI+W8nj8fKpxHV7zzHYyxQe9g/fKk0+pQRnfa9StTLb1RCqV+gG6uUpzPT0
    9xD69q9ehdMBZwTzh9v0wqm4VS+ol3dNzyBLNAbflJdbz4OQ4q7zRqV0TSHIqQUH
    lMFymDH2/FcmUwNn/Oj7dMcFwvwk2Jb/+d5acY8Zmi5ME80velX7mZHFgs22hCf3
    +N2HIuoNj9HzYLkTr3OASfIS3IZvGHO4yFJtiUsOHoW3J7BrsmN9J9cxiuJs6Kcd
    Rx6ZNWjOo4q0sojBEeaYz/6h07TWbRdc+aAxfCUUUJXPAgMBAAE=
    -----END PUBLIC KEY-----
    """;
    internal static bool ValidDeviceId(string value) => value.Length is >= 6 and <= 160 &&
        value.All(c => char.IsAsciiLetterOrDigit(c) || "#.-:=".Contains(c));

    internal static string ParseDeviceId(string response)
    {
        var lines = response.TrimEnd('\0').Split(['\r', '\n'], StringSplitOptions.RemoveEmptyEntries | StringSplitOptions.TrimEntries);
        foreach (var line in lines.OrderByDescending(s => s.StartsWith("duid:", StringComparison.OrdinalIgnoreCase)))
        {
            if (line.StartsWith("cmd_ret:", StringComparison.OrdinalIgnoreCase)) continue;
            string id = (line.StartsWith("duid:", StringComparison.OrdinalIgnoreCase) ? line[5..] : line).Trim().Trim('"', '\'');
            if (ValidDeviceId(id) && !id.Contains("error", StringComparison.OrdinalIgnoreCase))
                return id.ToUpperInvariant();
        }
        throw new TvSetupException("Could not read the Samsung device ID. Check Developer Mode and restart the TV.");
    }

    internal static async Task<string> DeviceId(ISdbDevice tv, Dictionary<string, string> caps, CancellationToken ct)
    {
        if (caps.TryGetValue("duid", out var id) && ValidDeviceId(id.TrimEnd('\0', '\r')))
            return id.TrimEnd('\0', '\r').ToUpperInvariant();
        var command = caps.GetValueOrDefault("product_version")?.Trim() == "1.0" ? "0 getduidgadget" : "0 getduid";
        return ParseDeviceId(await tv.ShellCommandAsync(command, ct));
    }

    internal static IPAddress HomeTv(string text)
    {
        if (IPAddress.TryParse(text, out var ip) && ip.ToString() == text &&
            ip.GetAddressBytes() is [10, _, _, _] or [192, 168, _, _] or [172, >= 16 and <= 31, _, _])
        {
            foreach (var nic in NetworkInterface.GetAllNetworkInterfaces())
            {
                if (nic.OperationalStatus != OperationalStatus.Up ||
                    nic.NetworkInterfaceType is not (NetworkInterfaceType.Ethernet or NetworkInterfaceType.Wireless80211)) continue;
                foreach (var a in nic.GetIPProperties().UnicastAddresses)
                {
                    if (a.Address.AddressFamily != AddressFamily.InterNetwork || a.PrefixLength is < 1 or > 30) continue;
                    var address = ip.GetAddressBytes();
                    var mask = a.IPv4Mask.GetAddressBytes();
                    var own = a.Address.GetAddressBytes();
                    if (!ip.Equals(a.Address) && Enumerable.Range(0, 4).All(i => (address[i] & mask[i]) == (own[i] & mask[i])) &&
                        Enumerable.Range(0, 4).Any(i => (address[i] & ~mask[i]) != 0) &&
                        Enumerable.Range(0, 4).Any(i => (address[i] | mask[i]) != 255)) return ip;
                }
            }
        }
        throw new TvSetupException("Use the TV’s private IPv4 address on the same home network as this PC.");
    }

    // Only accept a TV's reply address. Never follow an advertised URL.
    public static async Task<string[]> Find(string local, CancellationToken ct)
    {
        using var udp = new UdpClient(new IPEndPoint(IPAddress.Parse(local), 0));
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromSeconds(4));
        var found = new HashSet<string>();
        foreach (string device in new[] { "urn:samsung.com:service:MultiScreenService:1", "urn:schemas-upnp-org:device:MediaRenderer:1" })
        {
            var query = Encoding.ASCII.GetBytes("M-SEARCH * HTTP/1.1\r\nHOST: 239.255.255.250:1900\r\nMAN: \"ssdp:discover\"\r\nMX: 2\r\nST: " + device + "\r\n\r\n");
            await udp.SendAsync(query, new IPEndPoint(IPAddress.Parse("239.255.255.250"), 1900), ct);
        }
        try
        {
            while (found.Count < 20)
            {
                var reply = await udp.ReceiveAsync(timeout.Token);
                if (reply.Buffer.Length > 8192 || !Encoding.ASCII.GetString(reply.Buffer).Contains("samsung", StringComparison.OrdinalIgnoreCase)) continue;
                try { found.Add(HomeTv(reply.RemoteEndPoint.Address.ToString()).ToString()); }
                catch (TvSetupException) { }
            }
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested) { }
        return found.Order().ToArray();
    }
}

public sealed partial class PhoneRemoteHost
{
    private readonly Dictionary<string, string> tvVersions = [], tvAvailable = [], installRequests = [];
    private readonly HashSet<string> checkRequests = [];
    // Protect disk transactions separately. Never hold the session lock for DPAPI or TV file I/O.
    // A replacement host can start while the old one finishes a protected write.
    // Share the disk lock across instances. The UI only reads localAutomatic.
    private static readonly object TvFiles = new();
    private readonly Dictionary<string, bool> localAutomatic = [];
    internal Task TvSettingsLoaded { get; }
    private Task LoadTvSettings(string[] ids)
    {
        if (ids.Length == 0 || options.TvProtection == null || options.TvUpdateDirectory == null)
            return Task.CompletedTask;
        return Task.Run(() =>
        {
            foreach (var id in ids)
            {
                if (lifetime.IsCancellationRequested) return;
                try
                {
                    lock (TvFiles)
                    {
                        var settings = LocalSettings(id);
                        if (settings != null)
                            lock (gate)
                                if (phones.Any(p => p.Television && p.Id == id)) localAutomatic[id] = settings.Automatic;
                    }
                }
                catch (Exception error) when (error is IOException or UnauthorizedAccessException or CryptographicException or InvalidDataException or JsonException)
                {
                    lock (gate) tvStatus[id] = "Could not read the local TV enrollment. Check the Windows account and profile.";
                }
            }
            if (!lifetime.IsCancellationRequested) Changed?.Invoke();
        });
    }
    private ITvKeyProtection Protection => options.TvProtection ?? throw new TvSetupException("TV signing needs the Windows app.");
    private string TvFolder => options.TvUpdateDirectory ?? throw new TvSetupException("TV updates are unavailable.");
    private static byte[] Binding(string id) => SHA256.HashData(Encoding.UTF8.GetBytes("BlackPearl TV profile v1 " + id));
    private string ProfilePath(string device) => Path.Combine(TvFolder, "profiles", Convert.ToHexString(Binding(device)) + ".bin");
    private string LocalPath(string id) => PhoneRemoteProtocol.IsHex(id, 32) ? Path.Combine(TvFolder, id + ".local") : throw new InvalidDataException();

    private void RemoveLocalEnrollment(string id)
    {
        if (options.TvUpdateDirectory == null || !PhoneRemoteProtocol.IsHex(id, 32)) return;
        // Each pairing gets a new random ID. This file cannot authorize another
        // session, even if cleanup is delayed or Windows denies its deletion.
        string path = LocalPath(id);
        _ = Task.Run(() =>
        {
            try { lock (TvFiles) File.Delete(path); }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException) { }
        });
    }

    private static void SaveFile(string path, byte[] bytes, CancellationToken ct = default)
    {
        Directory.CreateDirectory(Path.GetDirectoryName(path)!);
        string tmp = path + "." + Guid.NewGuid().ToString("N");
        try
        {
            File.WriteAllBytes(tmp, bytes);
            ct.ThrowIfCancellationRequested();
            File.Move(tmp, path, true);
        }
        finally { File.Delete(tmp); }
    }

    public TvSigningProfile? SavedProfile(TvDeviceInfo tv)
    {
        var path = ProfilePath(tv.DeviceId);
        if (!File.Exists(path)) return null;
        return TvSigningProfile.Restore(tv.DeviceId, File.ReadAllBytes(path), Protection, Binding(tv.DeviceId));
    }

    public string? ConnectedTvAddress(string id)
    {
        lock (gate) return sessions.GetValueOrDefault(id) is { Television: true, Open: true } s &&
            IsCurrentHome(s) ? s.LocalPeer : null;
    }

    private TvLocalSettings? LocalSettings(string id)
    {
        if (options.TvUpdateDirectory == null || options.TvProtection == null || !PhoneRemoteProtocol.IsHex(id, 32)) return null;
        var file = LocalPath(id);
        return !File.Exists(file) ? null : JsonSerializer.Deserialize<TvLocalSettings>(
            Protection.Unprotect(File.ReadAllBytes(file), Binding("paired-" + id))) ?? throw new InvalidDataException();
    }

    private void SaveSettings(string id, TvLocalSettings settings)
    {
        var bytes = Protection.Protect(JsonSerializer.SerializeToUtf8Bytes(settings), Binding("paired-" + id));
        lifetime.Token.ThrowIfCancellationRequested();
        lock (gate)
            if (!phones.Any(p => p.Television && p.Id == id)) throw new TvSetupException("This TV is no longer paired.");
        SaveFile(LocalPath(id), bytes, lifetime.Token);
        lock (gate)
        {
            if (!phones.Any(p => p.Television && p.Id == id)) return;
            localAutomatic[id] = settings.Automatic;
            nextCheck.Remove(id); checkRequests.Remove(id); installRequests.Remove(id); tvAvailable.Remove(id);
        }
        StatusForTv(id, settings.Automatic ? "Automatic TV updates on. Waiting for the TV library to be idle." : "Automatic TV updates off.");
    }

    public TvUpdateView TvInfo(string id)
    {
        lock (gate)
        {
            bool local = localAutomatic.TryGetValue(id, out var automatic);
            return new(tvVersions.GetValueOrDefault(id), tvAvailable.GetValueOrDefault(id), automatic, local);
        }
    }

    public Task EnableTvUpdatesAsync(string id, bool enabled) => Task.Run(() =>
    {
        lock (TvFiles)
        {
            lifetime.Token.ThrowIfCancellationRequested();
            var settings = LocalSettings(id) ?? throw new TvSetupException("Set up local signing for this TV first.");
            SaveSettings(id, settings with { Automatic = enabled });
        }
    }, lifetime.Token);

    public void RequestTvInstall(string id, string version)
    {
        lock (gate)
        {
            if (tvAvailable.GetValueOrDefault(id) != version) return;
            installRequests[id] = version;
            nextCheck.Remove(id);
        }
        StatusForTv(id, "Waiting for the TV library to be idle before installing.");
    }

    public async Task<TvDeviceInfo> IdentifyTv(string address, CancellationToken ct)
    {
        using var limit = CancellationTokenSource.CreateLinkedTokenSource(ct, lifetime.Token);
        limit.CancelAfter(TimeSpan.FromSeconds(18));
        await updateSlot.WaitAsync(limit.Token);
        try
        {
            var ip = TvSetup.HomeTv(address);
            SdbTcpDevice.KeyDirectory = Path.Combine(TvFolder, "device-key");
            await using var device = new SdbTcpDevice(ip);
            await device.ConnectAsync(limit.Token);
            var caps = await device.CapabilityAsync(limit.Token);
            return new(address, await TvSetup.DeviceId(device, caps, limit.Token));
        }
        finally { updateSlot.Release(); }
    }

    public async Task ConfigureLocalTv(TvDeviceInfo target, TvSigningProfile profile, string? pairedId, CancellationToken ct)
    {
        using var linked = CancellationTokenSource.CreateLinkedTokenSource(ct, lifetime.Token);
        ct = linked.Token;
        await updateSlot.WaitAsync(ct);
        try
        {
            var ip = TvSetup.HomeTv(target.Address);
            if (target.DeviceId != profile.DeviceId) throw new TvSetupException("This profile is for a different TV.");
            var protectedProfile = profile.Protect(Protection, Binding(target.DeviceId));
            if (pairedId != null)
            {
                lock (TvFiles)
                {
                    if (ConnectedTvAddress(pairedId) != target.Address) throw new TvSetupException("Reconnect the paired TV first.");
                    var previous = LocalSettings(pairedId);
                    if (previous != null && (previous.Author != profile.AuthorId || previous.DeviceId != target.DeviceId))
                        throw new TvSetupException("Use this TV's original author certificate and device ID.");
                    SaveFile(ProfilePath(target.DeviceId), protectedProfile, ct);
                    SaveSettings(pairedId, new(target.Address, target.DeviceId, profile.AuthorId, previous?.Automatic == true));
                }
                return;
            }
            bool NewInstall()
            {
                lock (gate) return !sessions.Values.Any(s => s.Television && s.PhoneId != "pair" && s.LocalPeer == target.Address && s.Open);
            }
            if (!NewInstall()) throw new TvSetupException("This TV is connected. Use Manage TV under Paired phones and TVs.");
            var feed = new TvUpdateFeed(downloads, new Uri(TvUpdateFeed.Portable));
            var release = await feed.Offer(TvSetup.Publisher, "portable", options.AppVersion, ct);
            var widget = await profile.Sign(release, await feed.Widget(release, null, ct), ct);
            SdbTcpDevice.KeyDirectory = Path.Combine(TvFolder, "device-key");
            await using var device = new SdbTcpDevice(ip);
            if (!await InstallPrivateWidget(device, widget, () => Task.FromResult(NewInstall()), ct, target.DeviceId))
                throw new TvSetupException("The TV connected during setup. Use Manage TV to update it.");
            lock (TvFiles) SaveFile(ProfilePath(target.DeviceId), protectedProfile, ct);
        }
        finally { updateSlot.Release(); }
    }
}
