using System.Diagnostics;
using System.IO.Compression;
using System.Net;
using TizenSdb.SdbClient;
using System.Security.Cryptography;
using System.Text.Json;
using System.Xml;
using System.Xml.Linq;

namespace BlackPearl.Core;

// The desktop verifies the pinned release key and the exact WGT. The TV still validates
// Samsung's author and distributor signatures, device eligibility and package identity.
public sealed record TvRelease(string AppId, string Channel, string Version, string MinHost,
    DateTimeOffset Expires, string Package, string Sha256, bool Encrypted = false)
{
    private sealed record Envelope(string Payload, string Signature);
    private static readonly JsonSerializerOptions Json = new(JsonSerializerDefaults.Web);
    public const string Id = "BPearlTV01.BlackPearl";

    public static System.Version ParseVersion(string? value)
    {
        if (!System.Version.TryParse(value, out var parsed) || parsed.Build < 0 ||
            parsed.Revision != -1 || parsed.ToString(3) != value)
            throw new InvalidDataException("Expected a three-part version.");
        return parsed;
    }

    public static TvRelease Verify(byte[] envelope, string publicKey, string channel, string host)
    {
        var signed = JsonSerializer.Deserialize<Envelope>(envelope, Json) ?? throw new InvalidDataException();
        var payload = Convert.FromBase64String(signed.Payload);
        using var key = RSA.Create();
        key.ImportFromPem(publicKey);
        if (key.KeySize < 2048 || !key.VerifyData(payload, Convert.FromBase64String(signed.Signature),
            HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1)) throw new InvalidDataException("Invalid release signature.");
        var offer = JsonSerializer.Deserialize<TvRelease>(payload, Json) ?? throw new InvalidDataException();
        if (offer.AppId != Id || string.IsNullOrWhiteSpace(channel) || offer.Channel != channel ||
            offer.Expires <= DateTimeOffset.UtcNow || ParseVersion(offer.MinHost) > ParseVersion(host) ||
            (channel == "portable" && offer.Encrypted) ||
            offer.Package != $"BlackPearl-{ParseVersion(offer.Version)}" +
                (channel == "portable" ? "-portable.zip" : offer.Encrypted ? ".wgt.enc" : ".wgt") || !PhoneRemoteProtocol.IsHex(offer.Sha256, 64))
            throw new InvalidDataException("Wrong app, channel, host version, package name or expiry.");
        return offer;
    }

    // Encrypted private feeds keep the Samsung distributor data out of public release storage.
    // The pinned RSA signature authenticates the *plaintext* digest independently of the read key.
    public byte[] OpenPackage(byte[] download, string? feedKey)
    {
        if (Encrypted != (feedKey != null)) throw new InvalidDataException("Unexpected TV feed format.");
        var widget = download;
        if (Encrypted)
        {
            var key = Convert.FromBase64String(feedKey!);
            try
            {
                if (key.Length != 32 || download.Length <= 28) throw new InvalidDataException("Invalid private TV package.");
                using var aes = new AesGcm(key, 16);
                widget = new byte[download.Length - 28];
                aes.Decrypt(download.AsSpan(0, 12), download.AsSpan(28), download.AsSpan(12, 16), widget);
            }
            finally { CryptographicOperations.ZeroMemory(key); }
        }
        if (Channel == "portable") ValidatePortable(widget);
        else ValidatePackage(widget);
        return widget;
    }

    internal void ValidatePortable(byte[] bytes)
    {
        if (Channel != "portable" || Encrypted || bytes.Length > 32 * 1024 * 1024 ||
            !Convert.ToHexString(SHA256.HashData(bytes)).Equals(Sha256, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("Wrong portable TV build.");
        using var zip = new ZipArchive(new MemoryStream(bytes), ZipArchiveMode.Read);
        string[] names = ["NOTICE.txt", "OFL.txt", "SourceSerif4.ttf", "config.xml", "icon.png", "index.html", "tv.css", "tv.js"];
        if (!zip.Entries.Select(e => e.FullName).Order(StringComparer.Ordinal).SequenceEqual(names) ||
            zip.Entries.Any(e => e.Length is <= 0 or > 32 * 1024 * 1024) ||
            zip.Entries.Sum(e => e.Length) > 32 * 1024 * 1024)
            throw new InvalidDataException("Unexpected content in portable TV build.");
        ValidateIdentity(zip.GetEntry("config.xml")!);
    }

    public void ValidatePackage(byte[] wgt)
    {
        if (!Convert.ToHexString(SHA256.HashData(wgt)).Equals(Sha256, StringComparison.OrdinalIgnoreCase))
            throw new InvalidDataException("TV package digest mismatch.");
        using var zip = new ZipArchive(new MemoryStream(wgt), ZipArchiveMode.Read);
        var config = zip.Entries.Single(e => e.FullName == "config.xml");
        if (config.Length > 65536 || zip.GetEntry("author-signature.xml") is not { Length: > 0 } ||
            zip.GetEntry("signature1.xml") is not { Length: > 0 }) throw new InvalidDataException("Expected a signed widget.");
        ValidateIdentity(config);
    }

    private void ValidateIdentity(ZipArchiveEntry config)
    {
        if (config.Length > 65536) throw new InvalidDataException("Invalid config size.");
        using var stream = config.Open();
        using var reader = XmlReader.Create(stream, new() { DtdProcessing = DtdProcessing.Prohibit, MaxCharactersInDocument = 65536 });
        var widget = XElement.Load(reader);
        var app = widget.Elements(XName.Get("application", "http://tizen.org/ns/widgets")).SingleOrDefault();
        if ((string?)widget.Attribute("version") != Version || (string?)app?.Attribute("id") != Id ||
            (string?)app.Attribute("package") != "BPearlTV01") throw new InvalidDataException("Widget identity mismatch.");
    }
}

public sealed partial class PhoneRemoteHost
{
    internal sealed record TvEnrollment(string Address, string Feed, string PublicKey, string Channel,
        string? Tizen = null, string? Sdb = null, string? Transport = null, string? FeedKey = null)
    {
        public bool BuiltIn => Transport switch
        {
            "builtin" when Tizen == null && Sdb == null && FeedKey != null &&
                Convert.FromBase64String(FeedKey).Length == 32 => true,
            null when FeedKey == null && !string.IsNullOrEmpty(Tizen) && !string.IsNullOrEmpty(Sdb) => false,
            _ => throw new InvalidDataException("Incomplete TV enrollment.")
        };
    }
    private sealed record TvPreparation(PhoneRemoteSession Target, string Nonce, TaskCompletionSource Ready);
    private TvPreparation? preparing;
    private readonly SemaphoreSlim updateSlot = new(1);
    private readonly Dictionary<string, long> nextCheck = new();
    private readonly Dictionary<string, string> tvStatus = new();
    private static readonly HttpClient downloads = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(60), MaxResponseContentBufferSize = 32 * 1024 * 1024 };

    public string? TvUpdateStatus(string id) { lock (gate) return tvStatus.GetValueOrDefault(id); }
    public void CheckTvUpdate(string id)
    {
        lock (gate)
        {
            nextCheck.Remove(id);
            checkRequests.Add(id);
            tvStatus[id] = "Waiting for BlackPearl to be open and idle on the TV.";
        }
    }

    private void OnTvReady(PhoneRemoteSession s, string? nonce)
    {
        lock (gate)
            if (preparing is { } p && p.Target == s && p.Nonce == nonce)
                p.Ready.TrySetResult();
    }

    private void OnTvState(PhoneRemoteSession s, JsonElement report)
    {
        if (options.TvUpdateDirectory == null || !PhoneRemoteProtocol.IsHex(s.PhoneId, 32) ||
            !Version.TryParse(Text(report, "version"), out var current) || current.Build < 0 || current.Revision != -1) return;
        var id = s.PhoneId;
        bool changed;
        lock (gate)
        {
            changed = tvVersions.GetValueOrDefault(id) != current.ToString();
            tvVersions[id] = current.ToString();
            if (changed) tvAvailable.Remove(id);
        }
        if (changed) Changed?.Invoke();
        if (!report.TryGetProperty("idle", out var idle) || idle.ValueKind != JsonValueKind.True) return;
        _ = ScheduleTvCheck(id, async () =>
        {
            try { await UpdateTelevision(s, current, lifetime.Token); }
            catch (OperationCanceledException) when (lifetime.IsCancellationRequested) { }
            catch (Exception e)
            {
                lock (gate) installRequests.Remove(id);
                var message = e switch
                {
                    TvSetupException setup => setup.Message,
                    HttpRequestException or OperationCanceledException => "Cannot reach update feed. Check the connection.",
                    TimeoutException => "TV installation timed out. Check Developer Mode and PC access.",
                    InvalidDataException or CryptographicException or JsonException or FormatException or XmlException =>
                        "Update rejected. Check package, signing key, feed and compatible PC version.",
                    _ => "Check the TV address, certificates and Developer Mode access."
                };
                StatusForTv(id, message);
                SendMessage(s, new { type = "tv-update-error", message });
            }
        });
    }

    internal Task? ScheduleTvCheck(string id, Func<Task> update)
    {
        lock (gate)
        {
            if (Environment.TickCount64 < nextCheck.GetValueOrDefault(id) || !updateSlot.Wait(0)) return null;
            nextCheck[id] = Environment.TickCount64 + 10 * 60_000;
        }
        return Task.Run(async () =>
        {
            try { await update(); }
            finally
            {
                lock (gate) preparing = null;
                updateSlot.Release();
            }
        });
    }

    internal async Task<bool> WaitForTvReady(string id, Task ready, Func<bool> stillPaired, CancellationToken ct)
    {
        var response = await Task.WhenAny(ready, Task.Delay(5000, ct));
        ct.ThrowIfCancellationRequested();
        if (response == ready && stillPaired()) return true;
        // Idle heartbeats alone must not trigger repeated downloads and signing.
        // Keep the scheduled cooldown until an explicit check or install.
        StatusForTv(id, "Update deferred until the TV is idle.");
        return false;
    }

    private void StatusForTv(string id, string message)
    {
        lock (gate) tvStatus[id] = message;
        Changed?.Invoke();
    }

    private async Task UpdateTelevision(PhoneRemoteSession s, Version current, CancellationToken ct)
    {
        var id = s.PhoneId;
        bool manual;
        string? requested;
        lock (gate)
        {
            manual = checkRequests.Remove(id);
            requested = installRequests.GetValueOrDefault(id);
        }
        var local = LocalSettings(id);
        var config = Path.Combine(options.TvUpdateDirectory!, id + ".json");
        if (local == null && !File.Exists(config))
        {
            if (TvUpdateStatus(id) != null) StatusForTv(id, "Choose Manage TV to set up local signing on this PC first.");
            return;
        }
        var enrollment = local != null
            ? new TvEnrollment(local.Address, TvUpdateFeed.Portable, TvSetup.Publisher, "portable")
            : JsonSerializer.Deserialize<TvEnrollment>(await File.ReadAllTextAsync(config, ct),
            new JsonSerializerOptions(JsonSerializerDefaults.Web)) ?? throw new InvalidDataException();
        if (enrollment.Address != s.LocalPeer || !System.Net.IPAddress.TryParse(enrollment.Address, out var ip)
            || ip.AddressFamily != System.Net.Sockets.AddressFamily.InterNetwork)
        {
            StatusForTv(id, "The TV address changed. Check its network settings and enroll the new address.");
            return;
        }
        if (!Uri.TryCreate(enrollment.Feed, UriKind.Absolute, out var feed) ||
            !(feed.Scheme == Uri.UriSchemeHttps || (feed.IsFile && feed.Host.Length == 0 && !feed.IsUnc)) ||
            feed.UserInfo.Length != 0 || feed.Fragment.Length != 0) throw new InvalidDataException();
        var builtIn = local != null || enrollment.BuiltIn;
        if (local == null && (enrollment.Channel == "portable" || enrollment.Feed == TvUpdateFeed.Portable))
            throw new InvalidDataException();
        if (builtIn && (feed.Scheme != Uri.UriSchemeHttps ||
            ip.GetAddressBytes() is not ([10, ..] or [192, 168, ..] or [172, >= 16 and <= 31, ..])))
            throw new InvalidDataException();
        var receipt = Path.Combine(options.TvUpdateDirectory!, id + ".installed");
        var last = File.Exists(receipt) ? TvRelease.ParseVersion(await File.ReadAllTextAsync(receipt, ct)) : current;
        if (last > current)
        {
            StatusForTv(id, $"Installer reported {last} installed. TV still reports {current}. Confirm the version before retrying.");
            return;
        }
        if (local is { Automatic: false } && !manual && requested == null)
        {
            if (File.Exists(receipt) && last == current && TvUpdateStatus(id)?.StartsWith("Installer reported ", StringComparison.Ordinal) == true)
                StatusForTv(id, $"TV confirmed {current}.");
            return;
        }
        StatusForTv(id, $"TV confirmed {current}. Checking for updates…");
        var updates = new TvUpdateFeed(downloads, feed);
        var offer = await updates.Offer(enrollment.PublicKey, enrollment.Channel, options.AppVersion, ct);
        if (TvRelease.ParseVersion(offer.Version) <= current)
        {
            lock (gate) { tvAvailable.Remove(id); installRequests.Remove(id); }
            StatusForTv(id, $"TV confirmed {current}. Up to date.");
            return;
        }
        if (local != null)
        {
            lock (gate) tvAvailable[id] = offer.Version;
            if (!local.Automatic && requested != offer.Version)
            {
                lock (gate) installRequests.Remove(id);
                StatusForTv(id, $"TV update {offer.Version} is available.");
                return;
            }
            TvSetup.HomeTv(local.Address);
        }
        StatusForTv(id, $"Downloading TV version {offer.Version}.");
        if (offer.Encrypted != (builtIn && local == null)) throw new InvalidDataException();
        var wgt = await updates.Widget(offer, enrollment.FeedKey, ct);
        if (local != null)
        {
            var profile = SavedProfile(new(local.Address, local.DeviceId));
            if (profile == null || profile.AuthorId != local.Author)
                throw new TvSetupException("Import this TV's original author and distributor profile again.");
            wgt = await profile.Sign(offer, wgt, ct);
        }
        bool StillPaired() => IsCurrentHome(s) && s.Open && s.LocalPeer == enrollment.Address &&
            (local == null || (LocalSettings(id) == local && (local.Automatic || Requested())));
        bool Requested() { lock (gate) return installRequests.GetValueOrDefault(id) == offer.Version; }
        if (!StillPaired()) return;

        async Task<bool> Prepare()
        {
            if (!StillPaired()) return false;
            var prepare = new TvPreparation(s, PhoneRemoteProtocol.NewHex(16), new(TaskCreationOptions.RunContinuationsAsynchronously));
            lock (gate) preparing = prepare;
            SendMessage(s, new { type = "tv-prepare", nonce = prepare.Nonce });
            if (!await WaitForTvReady(id, prepare.Ready.Task, StillPaired, ct)) return false;
            StatusForTv(id, $"Installing {offer.Version} on the TV.");
            return StillPaired();
        }

        // Stage before asking for the short idle window. Never uninstall as a fallback.
        if (builtIn)
        {
            SdbTcpDevice.KeyDirectory = Path.Combine(options.TvUpdateDirectory!, "device-key");
            await using var tv = new SdbTcpDevice(ip);
            if (!await InstallPrivateWidget(tv, wgt, Prepare, ct, local?.DeviceId)) return;
        }
        else
        {
            // Existing explicit SDK enrollments retain their original transport.
            var stage = Directory.CreateTempSubdirectory("BlackPearlTV-");
            try
            {
                await File.WriteAllBytesAsync(Path.Combine(stage.FullName, "BlackPearl.wgt"), wgt, ct);
                var target = ip + ":26101";
                await RunSdk(enrollment.Sdb!, stage.FullName, "connect " + target, ct);
                if (!await Prepare()) return;
                var result = await RunSdk(enrollment.Tizen!, stage.FullName, $"install -s {target} -n BlackPearl.wgt -- .", ct);
                if (result.Contains("not successfully", StringComparison.OrdinalIgnoreCase) ||
                    (!result.Contains("successfully", StringComparison.OrdinalIgnoreCase) &&
                     !result.Contains("install completed", StringComparison.OrdinalIgnoreCase)))
                    throw new IOException("No SDK installation confirmation.");
            }
            finally { try { stage.Delete(true); } catch (IOException) { } }
        }
        await File.WriteAllTextAsync(receipt + ".tmp", offer.Version, ct);
        File.Move(receipt + ".tmp", receipt, true);
        StatusForTv(id, $"Installer reported {offer.Version}. Waiting for the TV to confirm.");
        lock (gate) { nextCheck.Remove(id); installRequests.Remove(id); tvAvailable.Remove(id); }
    }

    internal static async Task<bool> InstallPrivateWidget(ISdbDevice tv, byte[] widget, Func<Task<bool>> prepare, CancellationToken ct, string? expectedDevice = null)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var token = timeout.Token;
        try
        {
            timeout.CancelAfter(TimeSpan.FromSeconds(60));
            await tv.ConnectAsync(token);
            // Samsung TV web-widget staging area. Only a fixed BlackPearl installation request
            // can be sent, regardless of feed, settings or device-provided strings.
            var capabilities = await tv.CapabilityAsync(token);
            if (expectedDevice != null && await TvSetup.DeviceId(tv, capabilities, token) != expectedDevice)
                throw new TvSetupException("A different TV answered at this address. Reconnect the original TV.");
            var path = capabilities.GetValueOrDefault("sdk_toolpath")?.TrimEnd('\r', '\0') switch
            {
                "/opt/usr/apps/tmp" => "/opt/usr/apps/tmp/BlackPearl.wgt",
                "/home/owner/share/tmp/sdk_tools" => "/home/owner/share/tmp/sdk_tools/BlackPearl.wgt",
                _ => throw new IOException("Unknown TV staging directory.")
            };
            using var input = new MemoryStream(widget, writable: false);
            await tv.PushAsync(input, path, ct: token);
            timeout.CancelAfter(TimeSpan.FromSeconds(60));
            if (!await prepare()) return false;
            token.ThrowIfCancellationRequested();
            var log = await tv.ShellCommandAsync("0 vd_appinstall " + TvRelease.Id + " " + path, token);
            // cmd_ret:0 alone can accompany a failed installation.
            var lines = log.TrimEnd('\0').Split(['\r', '\n'], StringSplitOptions.TrimEntries);
            if (log.Contains("fail", StringComparison.OrdinalIgnoreCase) ||
                log.Contains("error", StringComparison.OrdinalIgnoreCase) ||
                lines.Any(line => line.StartsWith("cmd_ret:", StringComparison.OrdinalIgnoreCase) && line != "cmd_ret:0") ||
                !lines.Any(line => line == $"app_id[{TvRelease.Id}] install completed" ||
                    line == "install completed" || line == $"install completed[{TvRelease.Id}]"))
                throw new IOException("No TV installation confirmation.");
            return true;
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested) { throw new TimeoutException(); }
    }

    private static async Task<string> RunSdk(string path, string folder, string arguments, CancellationToken ct)
    {
        // Only local enrollment supplies executable paths. Arguments are constants and a parsed IPv4 address.
        if (!Path.IsPathFullyQualified(path) || !File.Exists(path) || path.IndexOfAny(['"', '%', '\r', '\n', '!']) >= 0)
            throw new IOException("Invalid SDK location.");
        var batch = path.EndsWith(".bat", StringComparison.OrdinalIgnoreCase);
        var info = new ProcessStartInfo
        {
            FileName = batch ? Path.Combine(Environment.SystemDirectory, "cmd.exe") : path,
            Arguments = batch ? $"/d /s /c \"\"{path}\" {arguments}\"" : arguments,
            WorkingDirectory = folder, UseShellExecute = false, CreateNoWindow = true,
            RedirectStandardError = true, RedirectStandardOutput = true
        };
        using var child = Process.Start(info) ?? throw new IOException();
        var output = child.StandardOutput.ReadToEndAsync();
        var errors = child.StandardError.ReadToEndAsync();
        try { await child.WaitForExitAsync(ct).WaitAsync(TimeSpan.FromSeconds(60), ct); }
        catch { if (!child.HasExited) child.Kill(true); throw; }
        var log = await output + "\n" + await errors;
        if (child.ExitCode != 0 || log.Contains("failed", StringComparison.OrdinalIgnoreCase))
            throw new IOException("SDK command failed.");
        return log;
    }
}
