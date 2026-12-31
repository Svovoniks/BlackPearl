using System.Security.Cryptography;
using System.Text.Json;

namespace BlackPearl.Core;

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
                    lock (gate) tvStatus[id] = "Could not read the saved TV settings. Check the Windows account and profile.";
                }
            }
            if (!lifetime.IsCancellationRequested) Changed?.Invoke();
        });
    }
    private string TvFolder => options.TvUpdateDirectory ?? throw new TvSetupException("TV updates are unavailable.");
    private TvProfiles Profiles => new(TvFolder, options.TvProtection);

    private void RemoveLocalEnrollment(string id)
    {
        if (options.TvUpdateDirectory == null || !PhoneRemoteProtocol.IsHex(id, 32)) return;
        // Each pairing gets a new random ID. This file cannot authorize another
        // session, even if cleanup is delayed or Windows denies its deletion.
        string path = TvProfiles.LocalPath(TvFolder, id);
        _ = Task.Run(() =>
        {
            try { lock (TvFiles) File.Delete(path); }
            catch (Exception error) when (error is IOException or UnauthorizedAccessException) { }
        });
    }

    public TvSigningProfile? SavedProfile(TvDeviceInfo tv) => Profiles.SavedProfile(tv);

    public string? ConnectedTvAddress(string id)
    {
        lock (gate) return sessions.GetValueOrDefault(id) is { Television: true, Open: true } s &&
            IsCurrentHome(s) ? s.LocalPeer : null;
    }

    private TvLocalSettings? LocalSettings(string id)
    {
        if (options.TvUpdateDirectory == null || options.TvProtection == null || !PhoneRemoteProtocol.IsHex(id, 32)) return null;
        return Profiles.LocalSettings(id);
    }

    private void SaveSettings(string id, TvLocalSettings settings)
    {
        Profiles.SaveSettings(id, settings, lifetime.Token, () =>
        {
            lock (gate)
                if (!phones.Any(p => p.Television && p.Id == id)) throw new TvSetupException("This TV is no longer paired.");
        });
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
            checkRequests.Add(id);
            nextCheck.Remove(id);
        }
        StatusForTv(id, "Return to the TV library to install. Older TV apps need 90 seconds without input.");
    }

    public async Task<TvDeviceInfo> IdentifyTv(string address, CancellationToken ct)
    {
        using var limit = CancellationTokenSource.CreateLinkedTokenSource(ct, lifetime.Token);
        limit.CancelAfter(TimeSpan.FromSeconds(18));
        await updateSlot.WaitAsync(limit.Token);
        try { return await TvSetup.Identify(address, TvFolder, limit.Token); }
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
            var protectedProfile = Profiles.Protect(target, profile);
            if (pairedId != null)
            {
                lock (TvFiles)
                {
                    if (ConnectedTvAddress(pairedId) != target.Address) throw new TvSetupException("Reconnect the paired TV first.");
                    var settings = TvProfiles.Enrollment(target, profile, LocalSettings(pairedId));
                    Profiles.SaveProfile(target, protectedProfile, ct);
                    SaveSettings(pairedId, settings);
                }
                return;
            }
            bool NewInstall()
            {
                lock (gate) return !sessions.Values.Any(s => s.Television && s.PhoneId != "pair" && s.LocalPeer == target.Address && s.Open);
            }
            if (!NewInstall()) throw new TvSetupException("This TV is connected. Use Manage TV under Paired phones and TVs.");
            await TvSetup.InstallNew(ip, TvFolder, options.AppVersion, profile, () => Task.FromResult(NewInstall()), ct);
            lock (TvFiles) Profiles.SaveProfile(target, protectedProfile, ct);
        }
        finally { updateSlot.Release(); }
    }
}
