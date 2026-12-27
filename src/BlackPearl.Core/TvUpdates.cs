using System.Diagnostics;
using System.Net;
using TizenSdb.SdbClient;
using System.Security.Cryptography;
using System.Text.Json;
using System.Xml;

namespace BlackPearl.Core;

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
        var updates = new TvUpdateFeed(TvUpdateFeed.Downloads, feed);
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
