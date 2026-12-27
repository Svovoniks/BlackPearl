using System.Net;
using System.Net.NetworkInformation;
using System.Net.Sockets;
using System.Text;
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

    internal static async Task<TvDeviceInfo> Identify(string address, string folder, CancellationToken ct)
    {
        var ip = HomeTv(address);
        SdbTcpDevice.KeyDirectory = Path.Combine(folder, "device-key");
        await using var device = new SdbTcpDevice(ip);
        await device.ConnectAsync(ct);
        var caps = await device.CapabilityAsync(ct);
        return new(address, await DeviceId(device, caps, ct));
    }

    internal static async Task InstallNew(IPAddress ip, string folder, string hostVersion, TvSigningProfile profile,
        Func<Task<bool>> prepare, CancellationToken ct)
    {
        var feed = new TvUpdateFeed(TvUpdateFeed.Downloads, new Uri(TvUpdateFeed.Portable));
        var release = await feed.Offer(Publisher, "portable", hostVersion, ct);
        var widget = await profile.Sign(release, await feed.Widget(release, null, ct), ct);
        SdbTcpDevice.KeyDirectory = Path.Combine(folder, "device-key");
        await using var device = new SdbTcpDevice(ip);
        if (!await PhoneRemoteHost.InstallPrivateWidget(device, widget, prepare, ct, profile.DeviceId))
            throw new TvSetupException("The TV connected during setup. Use Manage TV to update it.");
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
