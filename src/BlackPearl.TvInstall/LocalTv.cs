using BlackPearl.Core;
using System.Globalization;
using System.Security.Cryptography;
using System.Text.Json;
using System.Text.Json.Serialization;
using TizenSdb.SdbClient;

// One private process per setup window. Keep the identified device and any
// imported profile here. Only fixed messages and display data go back to GPUI.
internal sealed class LocalTv(string folder, ITvKeyProtection protection, TextReader input, TextWriter output)
{
    private readonly TvProfiles profiles = new(folder, protection);
    private TvDeviceInfo? target;
    private TvSigningProfile? profile;
    private TvDeviceInfo Target => target ?? throw new TvSetupException("Connect to the TV first.");
    private TvSigningProfile Profile => profile ?? throw new TvSetupException("Import the Samsung certificates first.");

    internal async Task Run()
    {
        while (await input.ReadLineAsync() is { } line)
        {
            TvReply reply;
            try
            {
                using var request = JsonDocument.Parse(line);
                reply = await Execute(request.RootElement);
            }
            catch (Exception error)
            {
                reply = new(Ok: false, Error: Message(error));
            }
            await Send(reply);
        }
    }

    private Task Send(TvReply reply) => output.WriteLineAsync(JsonSerializer.Serialize(reply, TvReplyJson.Default.TvReply));

    internal async Task<bool> Confirm(string action, string? version = null, bool? automatic = null)
    {
        await Send(new(Ok: null, Confirm: action, Version: version, Automatic: automatic));
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(10));
        if (await input.ReadLineAsync(timeout.Token) is not { } line) return false;
        using var response = JsonDocument.Parse(line);
        return response.RootElement.EnumerateObject().ToArray() is [{ Name: "allow", Value.ValueKind: JsonValueKind.True }];
    }

    private static string Message(Exception error) => error switch
    {
        TvSetupException setup => setup.Message,
        OperationCanceledException or TimeoutException => "The TV did not respond in time. Check the address and Developer Mode.",
        HttpRequestException => "Could not download the TV release. Check your connection and try again.",
        InvalidDataException => "Could not verify the TV profile or release. Check your setup and update BlackPearl on this PC.",
        CryptographicException => "Could not open the signing data. Check the Windows account, certificate files and passwords.",
        UnauthorizedAccessException => "Windows denied access to the selected folder or file.",
        _ => "Could not complete this step. Check TV access, installation permission and certificate files."
    };

    private static string? Expiry(TvSigningProfile? value) =>
        value?.Expires.ToLocalTime().ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);

    private static byte[] Certificate(string path)
    {
        if (!Path.IsPathFullyQualified(path)) throw new TvSetupException("Choose both certificate files.");
        using var stream = File.OpenRead(path);
        if (stream.Length is <= 0 or > 1024 * 1024) throw new TvSetupException("Unexpected certificate size.");
        var bytes = new byte[stream.Length];
        stream.ReadExactly(bytes);
        return bytes;
    }

    private TvLocalSettings RequiredSettings(string id) =>
        profiles.LocalSettings(id) ?? throw new TvSetupException("Set up local signing for this TV first.");

    private async Task<TvReply> Execute(JsonElement request)
    {
        string Get(string key) => request.GetProperty(key).GetString() ?? throw new JsonException();
        string? Optional(string key) => request.TryGetProperty(key, out var value) ? value.GetString() : null;
        var host = Get("hostVersion");
        TvRelease.ParseVersion(host);
        switch (Get("op"))
        {
            case "find":
                return new(Addresses: await TvSetup.Find(Get("pc"), CancellationToken.None));
            case "identify":
            {
                target = null;
                profile = null;
                using var limit = new CancellationTokenSource(TimeSpan.FromSeconds(18));
                target = await TvSetup.Identify(Get("address"), folder, limit.Token);
                string? note = null;
                try { profile = profiles.SavedProfile(target); }
                catch (Exception e) when (e is TvSetupException or CryptographicException or InvalidDataException or IOException or JsonException)
                {
                    note = "The saved signing profile needs renewal.";
                }
                return new(DeviceId: target.DeviceId, Expires: Expiry(profile), Note: note);
            }
            case "import":
            {
                profile = null;
                var first = Get("authorPassword");
                var second = Optional("distributorPassword");
                profile = TvSigningProfile.Import(Target.DeviceId, Certificate(Get("authorPath")), first,
                    Certificate(Get("distributorPath")), string.IsNullOrEmpty(second) ? first : second);
                return new(Expires: Expiry(profile));
            }
            case "backup":
            {
                var directory = Get("folder");
                if (!Path.IsPathFullyQualified(directory) || !Directory.Exists(directory))
                    throw new TvSetupException("Choose an existing backup folder.");
                Profile.BackUp(directory, Get("password"));
                return new();
            }
            case "install":
            {
                var ip = TvSetup.HomeTv(Target.Address);
                var bytes = profiles.Protect(Target, Profile);
                await TvSetup.InstallNew(ip, folder, host, Profile, () => Confirm("install"), CancellationToken.None);
                profiles.SaveProfile(Target, bytes, CancellationToken.None);
                return new();
            }
            case "save":
            {
                if (Target.Address != Get("address")) throw new TvSetupException("Reconnect the paired TV first.");
                TvSetup.HomeTv(Target.Address);
                var id = Get("id");
                var bytes = profiles.Protect(Target, Profile);
                var previous = profiles.LocalSettings(id);
                var settings = TvProfiles.Enrollment(Target, Profile, previous);
                if (!await Confirm("save") || profiles.LocalSettings(id) != previous)
                    throw new TvSetupException("The pairing changed. Reconnect the TV and try again.");
                profiles.SaveProfile(Target, bytes, CancellationToken.None);
                profiles.SaveSettings(id, settings, CancellationToken.None);
                return new(Automatic: settings.Automatic);
            }
            case "info":
            {
                var settings = profiles.LocalSettings(Get("id"));
                return new(Local: settings != null, Automatic: settings?.Automatic == true);
            }
            case "automatic":
            {
                var id = Get("id");
                var settings = RequiredSettings(id) with { Automatic = request.GetProperty("enabled").GetBoolean() };
                profiles.SaveSettings(id, settings, CancellationToken.None);
                return new(Automatic: settings.Automatic);
            }
            case "remove":
            {
                var path = TvProfiles.LocalPath(folder, Get("id"));
                try { File.Delete(path); }
                catch (DirectoryNotFoundException) { }
                return new();
            }
            case "update":
                return await Update(Get("id"), Get("address"), TvRelease.ParseVersion(Get("current")), host,
                    request.GetProperty("manual").GetBoolean(), Optional("requested"));
            default:
                throw new TvSetupException("Unknown TV setup operation.");
        }
    }

    private async Task<TvReply> Update(string id, string address, Version current, string host, bool manual, string? requested)
    {
        var local = RequiredSettings(id);
        void CheckSettings()
        {
            if (profiles.LocalSettings(id) != local)
                throw new TvSetupException("TV settings changed. Check for updates again.");
        }
        if (local.Address != address)
            throw new TvSetupException("The TV address changed. Check its network settings and enroll the new address.");
        if (!local.Automatic && !manual && requested == null)
            return new(Automatic: false, Status: $"TV confirmed {current}.");
        if (requested != null) TvRelease.ParseVersion(requested);

        var feed = new TvUpdateFeed(TvUpdateFeed.Downloads, new Uri(TvUpdateFeed.Portable));
        var offer = await feed.Offer(TvSetup.Publisher, "portable", host, CancellationToken.None);
        CheckSettings();
        if (TvRelease.ParseVersion(offer.Version) <= current)
            return new(Automatic: local.Automatic, Status: $"TV confirmed {current}. Up to date.");
        if (!local.Automatic && requested != offer.Version)
            return new(Automatic: false, Available: offer.Version, Status: $"TV update {offer.Version} is available.");

        var ip = TvSetup.HomeTv(address);
        var signer = profiles.SavedProfile(new(address, local.DeviceId));
        if (signer == null || signer.AuthorId != local.Author)
            throw new TvSetupException("Import this TV's original author and distributor profile again.");
        var zip = await feed.Widget(offer, null, CancellationToken.None);
        var widget = await signer.Sign(offer, zip, CancellationToken.None);
        // The Rust host checks the pairing, TV session, requested version and idle
        // nonce. Recheck the protected enrollment on both sides of that wait.
        async Task<bool> Prepare()
        {
            CheckSettings();
            var allowed = await Confirm("install", offer.Version, local.Automatic);
            CheckSettings();
            return allowed;
        }
        CheckSettings();
        SdbTcpDevice.KeyDirectory = Path.Combine(folder, "device-key");
        await using var device = new SdbTcpDevice(ip);
        if (!await PhoneRemoteHost.InstallPrivateWidget(device, widget, Prepare, CancellationToken.None, local.DeviceId))
            return new(Automatic: local.Automatic, Available: offer.Version, Status: "Update deferred until the TV is idle.");
        return new(Automatic: local.Automatic, Installed: offer.Version,
            Status: $"Installer reported {offer.Version}. Waiting for the TV to confirm.");
    }
}

internal sealed record TvReply(bool? Ok = true, string? Error = null, string? Confirm = null, string? Version = null,
    string[]? Addresses = null, string? DeviceId = null, string? Expires = null, string? Note = null, bool? Local = null,
    bool? Automatic = null, string? Available = null, string? Installed = null, string? Status = null);

[JsonSourceGenerationOptions(PropertyNamingPolicy = JsonKnownNamingPolicy.CamelCase, DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull)]
[JsonSerializable(typeof(TvReply))]
internal sealed partial class TvReplyJson : JsonSerializerContext;
