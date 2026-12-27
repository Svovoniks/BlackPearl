using System.Security.Cryptography;
using System.Text;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace BlackPearl.Core;

// Both Windows hosts use the same DPAPI bindings and disk format. The Samsung ID
// selects the reusable certificates. A pairing ID authorizes only its own updates.
internal sealed class TvProfiles(string folder, ITvKeyProtection? protection)
{
    private ITvKeyProtection Protection => protection ?? throw new TvSetupException("TV signing needs the Windows app.");
    private static byte[] Binding(string id) => SHA256.HashData(Encoding.UTF8.GetBytes("BlackPearl TV profile v1 " + id));
    private string ProfilePath(string device) => Path.Combine(folder, "profiles", Convert.ToHexString(Binding(device)) + ".bin");
    internal static string LocalPath(string folder, string id) => id is { Length: 32 } && id.All(Uri.IsHexDigit)
        ? Path.Combine(folder, id + ".local") : throw new InvalidDataException();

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

    internal TvSigningProfile? SavedProfile(TvDeviceInfo tv)
    {
        var path = ProfilePath(tv.DeviceId);
        if (!File.Exists(path)) return null;
        return TvSigningProfile.Restore(tv.DeviceId, File.ReadAllBytes(path), Protection, Binding(tv.DeviceId));
    }

    internal byte[] Protect(TvDeviceInfo tv, TvSigningProfile profile)
    {
        if (tv.DeviceId != profile.DeviceId) throw new TvSetupException("This profile is for a different TV.");
        return profile.Protect(Protection, Binding(tv.DeviceId));
    }

    internal void SaveProfile(TvDeviceInfo tv, byte[] protectedProfile, CancellationToken ct) =>
        SaveFile(ProfilePath(tv.DeviceId), protectedProfile, ct);

    internal TvLocalSettings? LocalSettings(string id)
    {
        var file = LocalPath(folder, id);
        return !File.Exists(file) ? null : JsonSerializer.Deserialize(
            Protection.Unprotect(File.ReadAllBytes(file), Binding("paired-" + id)), TvProfileJson.Default.TvLocalSettings)
            ?? throw new InvalidDataException();
    }

    internal static TvLocalSettings Enrollment(TvDeviceInfo target, TvSigningProfile profile, TvLocalSettings? previous)
    {
        if (previous != null && (previous.Author != profile.AuthorId || previous.DeviceId != target.DeviceId))
            throw new TvSetupException("Use this TV's original author certificate and device ID.");
        return new(target.Address, target.DeviceId, profile.AuthorId, previous?.Automatic == true);
    }

    internal void SaveSettings(string id, TvLocalSettings settings, CancellationToken ct, Action? beforeSave = null)
    {
        var file = LocalPath(folder, id);
        var bytes = Protection.Protect(JsonSerializer.SerializeToUtf8Bytes(settings, TvProfileJson.Default.TvLocalSettings), Binding("paired-" + id));
        ct.ThrowIfCancellationRequested();
        beforeSave?.Invoke();
        SaveFile(file, bytes, ct);
    }
}

[JsonSerializable(typeof(TvSigningProfile.Bundle))]
[JsonSerializable(typeof(TvLocalSettings))]
internal sealed partial class TvProfileJson : JsonSerializerContext;
