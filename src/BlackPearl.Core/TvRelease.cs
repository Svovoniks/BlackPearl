using System.IO.Compression;
using System.Security.Cryptography;
using System.Text.Json;
using System.Text.Json.Serialization;
using System.Xml;
using System.Xml.Linq;

namespace BlackPearl.Core;

// The desktop verifies the pinned release key and the exact WGT. The TV still validates
// Samsung's author and distributor signatures, device eligibility and package identity.
public sealed record TvRelease(string AppId, string Channel, string Version, string MinHost,
    DateTimeOffset Expires, string Package, string Sha256, bool Encrypted = false)
{
    public const string Id = "BPearlTV01.BlackPearl";
    internal sealed record Envelope(string Payload, string Signature);

    public static System.Version ParseVersion(string? value)
    {
        if (!System.Version.TryParse(value, out var parsed) || parsed.Build < 0 ||
            parsed.Revision != -1 || parsed.ToString(3) != value)
            throw new InvalidDataException("Expected a three-part version.");
        return parsed;
    }

    public static TvRelease Verify(byte[] envelope, string publicKey, string channel, string host)
    {
        var signed = JsonSerializer.Deserialize(envelope, TvReleaseJson.Default.Envelope) ?? throw new InvalidDataException();
        var payload = Convert.FromBase64String(signed.Payload);
        using var key = RSA.Create();
        key.ImportFromPem(publicKey);
        if (key.KeySize < 2048 || !key.VerifyData(payload, Convert.FromBase64String(signed.Signature),
            HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1)) throw new InvalidDataException("Invalid release signature.");
        var offer = JsonSerializer.Deserialize(payload, TvReleaseJson.Default.TvRelease) ?? throw new InvalidDataException();
        if (offer.AppId != Id || string.IsNullOrWhiteSpace(channel) || offer.Channel != channel ||
            offer.Expires <= DateTimeOffset.UtcNow || ParseVersion(offer.MinHost) > ParseVersion(host) ||
            (channel == "portable" && offer.Encrypted) ||
            offer.Package != $"BlackPearl-{ParseVersion(offer.Version)}" +
                (channel == "portable" ? "-portable.zip" : offer.Encrypted ? ".wgt.enc" : ".wgt") ||
            offer.Sha256 is not { Length: 64 } || !offer.Sha256.All(Uri.IsHexDigit))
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

[JsonSourceGenerationOptions(JsonSerializerDefaults.Web)]
[JsonSerializable(typeof(TvRelease.Envelope))]
[JsonSerializable(typeof(TvRelease))]
internal sealed partial class TvReleaseJson : JsonSerializerContext;
