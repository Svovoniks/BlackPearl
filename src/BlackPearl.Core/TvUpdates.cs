using TizenSdb.SdbClient;
using System.Security.Cryptography;
using System.Text.Json;
using System.Xml;

namespace BlackPearl.Core;

public sealed partial class PhoneRemoteHost
{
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
            tvStatus[id] = "Open the BlackPearl library on the TV to check for updates.";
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
        bool Flag(string name) => report.TryGetProperty(name, out var value) && value.ValueKind == JsonValueKind.True;
        _ = ScheduleTvCheck(id, Flag("idle"), Flag("manualUpdateReady"), async request =>
        {
            try { await UpdateTelevision(s, current, request, lifetime.Token); }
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

    internal readonly record struct TvCheck(bool Manual, string? Requested, bool OfferOnly);

    internal Task? ScheduleTvCheck(string id, bool idle, bool manualReady, Func<TvCheck, Task> update)
    {
        TvCheck request;
        lock (gate)
        {
            bool manual = checkRequests.Contains(id);
            string? requested = installRequests.GetValueOrDefault(id);
            bool offerOnly = manual && requested == null && localAutomatic.TryGetValue(id, out var automatic) && !automatic;
            if (!idle && !(manual && (manualReady || offerOnly))) return null;
            if (Environment.TickCount64 < nextCheck.GetValueOrDefault(id) || !updateSlot.Wait(0)) return null;
            // Only this attempt can skip the timer. A deferred install keeps
            // its version, but a background retry still needs full idle.
            checkRequests.Remove(id);
            request = new(manual, requested, offerOnly);
            nextCheck[id] = Environment.TickCount64 + 10 * 60_000;
        }
        return Task.Run(async () =>
        {
            try { await update(request); }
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

    private async Task UpdateTelevision(PhoneRemoteSession s, Version current, TvCheck request, CancellationToken ct)
    {
        var id = s.PhoneId;
        var (manual, requested, offerOnly) = request;
        var local = LocalSettings(id);
        if (local == null)
        {
            lock (gate)
            {
                localAutomatic.Remove(id);
                tvAvailable.Remove(id);
                installRequests.Remove(id);
            }
            if (manual || requested != null || TvUpdateStatus(id) != null)
                StatusForTv(id, "Choose Manage TV to set up local signing on this PC first.");
            return;
        }
        if ((offerOnly || requested != null) && local.Automatic)
            throw new TvSetupException("TV settings changed. Check for updates again.");
        if (local.Address != s.LocalPeer)
        {
            StatusForTv(id, "The TV address changed. Reconnect the TV and save its address in Manage TV.");
            return;
        }
        var receipt = Path.Combine(options.TvUpdateDirectory!, id + ".installed");
        var last = File.Exists(receipt) ? TvRelease.ParseVersion(await File.ReadAllTextAsync(receipt, ct)) : current;
        if (last > current)
        {
            StatusForTv(id, $"Installer reported {last} installed. TV still reports {current}. Confirm the version before retrying.");
            return;
        }
        if (!local.Automatic && !manual && requested == null)
        {
            if (File.Exists(receipt) && last == current && TvUpdateStatus(id)?.StartsWith("Installer reported ", StringComparison.Ordinal) == true)
                StatusForTv(id, $"TV confirmed {current}.");
            return;
        }
        StatusForTv(id, $"TV confirmed {current}. Checking for updates…");
        var updates = TvUpdateFeed.Official;
        var offer = await updates.Offer(options.AppVersion, ct);
        if (TvRelease.ParseVersion(offer.Version) <= current)
        {
            lock (gate) { tvAvailable.Remove(id); installRequests.Remove(id); }
            StatusForTv(id, $"TV confirmed {current}. Up to date.");
            return;
        }
        lock (gate) tvAvailable[id] = offer.Version;
        if (!local.Automatic && requested != offer.Version)
        {
            lock (gate) installRequests.Remove(id);
            StatusForTv(id, $"TV update {offer.Version} is available.");
            return;
        }
        var ip = TvSetup.HomeTv(local.Address);
        var profile = SavedProfile(new(local.Address, local.DeviceId));
        if (profile == null || profile.AuthorId != local.Author)
            throw new TvSetupException("Import this TV's original author and distributor profile again.");
        StatusForTv(id, $"Downloading TV version {offer.Version}.");
        var wgt = await profile.Sign(offer, await updates.Archive(offer, ct), ct);
        bool StillPaired() => IsCurrentHome(s) && s.Open && s.LocalPeer == local.Address &&
            LocalSettings(id) == local && (local.Automatic || Requested());
        bool Requested() { lock (gate) return installRequests.GetValueOrDefault(id) == offer.Version; }
        if (!StillPaired()) return;

        async Task<bool> Prepare()
        {
            if (!StillPaired()) return false;
            var prepare = new TvPreparation(s, PhoneRemoteProtocol.NewHex(16), new(TaskCreationOptions.RunContinuationsAsynchronously));
            lock (gate) preparing = prepare;
            SendMessage(s, new { type = "tv-prepare", nonce = prepare.Nonce, manual });
            if (!await WaitForTvReady(id, prepare.Ready.Task, StillPaired, ct)) return false;
            StatusForTv(id, $"Installing {offer.Version} on the TV.");
            return StillPaired();
        }

        SdbTcpDevice.KeyDirectory = Path.Combine(options.TvUpdateDirectory!, "device-key");
        await using var tv = new SdbTcpDevice(ip);
        if (!await InstallWidget(tv, wgt, Prepare, ct, local.DeviceId)) return;
        await File.WriteAllTextAsync(receipt + ".tmp", offer.Version, ct);
        File.Move(receipt + ".tmp", receipt, true);
        StatusForTv(id, $"Installer reported {offer.Version}. Waiting for the TV to confirm.");
        lock (gate) { nextCheck.Remove(id); installRequests.Remove(id); tvAvailable.Remove(id); }
    }
}
