using System.Formats.Asn1;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Security.Cryptography.Xml;
using System.Text.Json;
using System.Xml;
using TizenSdb.SigningManager;

namespace BlackPearl.Core;

// The Windows host supplies DPAPI. A headless server without a per-user vault
// cannot enroll, read or sign for a TV.
public interface ITvKeyProtection
{
    byte[] Protect(byte[] data, byte[] context);
    byte[] Unprotect(byte[] data, byte[] context);
}

public sealed class TvSetupException(string message) : Exception(message);

// Always handle the display's Samsung ID separately from the random BlackPearl pairing ID.
public sealed class TvSigningProfile
{
    internal sealed record Bundle(byte[] Author, byte[] Distributor, string Password);
    private readonly Bundle keys;
    public string AuthorId { get; }
    public string DeviceId { get; }
    public DateTime Expires { get; }

    private TvSigningProfile(Bundle keys, string deviceId, string authorId, DateTime expires)
    {
        this.keys = keys;
        DeviceId = deviceId;
        AuthorId = authorId;
        Expires = expires;
    }

    public static TvSigningProfile Import(string deviceId, byte[] author, string authorPassword, byte[] distributor, string distributorPassword)
    {
        if (!TvSetup.ValidDeviceId(deviceId) || string.IsNullOrEmpty(authorPassword) || string.IsNullOrEmpty(distributorPassword))
            throw new TvSetupException("Choose two password-protected Samsung certificates.");
        var password = Convert.ToHexString(RandomNumberGenerator.GetBytes(32));
        var a = Read(author, authorPassword, password, null);
        var d = Read(distributor, distributorPassword, password, deviceId);
        if (a.Id == d.Id) throw new TvSetupException("Choose different author and distributor certificates.");
        return new(new(a.Pfx, d.Pfx, password), deviceId, a.Id, a.Until < d.Until ? a.Until : d.Until);
    }

    private static (byte[] Pfx, string Id, DateTime Until) Read(byte[] bytes, string password, string exportPassword, string? deviceId)
    {
        if (bytes.Length is 0 or > 1024 * 1024) throw new TvSetupException("Invalid certificate file size.");
        var chain = X509CertificateLoader.LoadPkcs12Collection(bytes, password,
            X509KeyStorageFlags.EphemeralKeySet | X509KeyStorageFlags.Exportable);
        try
        {
            var cert = chain.Single(c => c.HasPrivateKey);
            using var key = cert.GetRSAPrivateKey();
            if (key == null || cert.Issuer == cert.Subject || cert.NotBefore.ToUniversalTime() > DateTime.UtcNow ||
                cert.NotAfter.ToUniversalTime() <= DateTime.UtcNow)
                throw new TvSetupException("Use valid, unexpired Samsung TV certificates.");
            var ids = DeviceIds(cert);
            if (deviceId == null && ids.Count > 0)
                throw new TvSetupException("The author file looks like a distributor certificate.");
            if (deviceId != null && !ids.Contains(deviceId))
                throw new TvSetupException("This distributor certificate does not include this TV. Add the displayed device ID and reissue it.");
            return (chain.Export(X509ContentType.Pkcs12, exportPassword)!, cert.GetCertHashString(HashAlgorithmName.SHA256),
                cert.NotAfter.ToUniversalTime());
        }
        finally { foreach (var cert in chain) cert.Dispose(); }
    }

    private static HashSet<string> DeviceIds(X509Certificate2 cert)
    {
        var result = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        const string prefix = "urn:tizen:deviceid=";
        if (cert.Extensions["2.5.29.17"] is not { } alt) return result;
        var names = new AsnReader(alt.RawData, AsnEncodingRules.DER).ReadSequence();
        var uri = new Asn1Tag(TagClass.ContextSpecific, 6);
        while (names.HasData)
        {
            if (!names.PeekTag().HasSameClassAndValue(uri)) { names.ReadEncodedValue(); continue; }
            var name = names.ReadCharacterString(UniversalTagNumber.IA5String, uri);
            if (name.StartsWith(prefix, StringComparison.OrdinalIgnoreCase)) result.Add(name[prefix.Length..]);
        }
        return result;
    }

    internal byte[] Protect(ITvKeyProtection protection, byte[] binding)
    {
        var bytes = JsonSerializer.SerializeToUtf8Bytes(keys, TvProfileJson.Default.Bundle);
        try { return protection.Protect(bytes, binding); }
        finally { CryptographicOperations.ZeroMemory(bytes); }
    }

    internal static TvSigningProfile Restore(string device, byte[] blob, ITvKeyProtection protection, byte[] binding)
    {
        var clear = protection.Unprotect(blob, binding);
        try
        {
            var bundle = JsonSerializer.Deserialize(clear, TvProfileJson.Default.Bundle) ?? throw new InvalidDataException();
            return Import(device, bundle.Author, bundle.Password, bundle.Distributor, bundle.Password);
        }
        finally { CryptographicOperations.ZeroMemory(clear); }
    }

    public void BackUp(string directory, string password)
    {
        if (password.Length < 12) throw new TvSetupException("Choose a backup password of at least 12 characters.");
        var a = Read(keys.Author, keys.Password, password, null);
        var d = Read(keys.Distributor, keys.Password, password, DeviceId);
        var folder = Directory.CreateDirectory(Path.Combine(directory, "BlackPearl-TV-" + Guid.NewGuid().ToString("N")[..10]));
        using (var f = new FileStream(Path.Combine(folder.FullName, "author.p12"), FileMode.CreateNew)) f.Write(a.Pfx);
        using (var f = new FileStream(Path.Combine(folder.FullName, "distributor.p12"), FileMode.CreateNew)) f.Write(d.Pfx);
    }

    internal async Task<byte[]> Sign(TvRelease offer, byte[] bytes, CancellationToken ct)
    {
        offer.ValidatePortable(bytes);
        if (Expires <= DateTime.UtcNow) throw new TvSetupException("Renew the Samsung certificates for this TV.");
        ct.ThrowIfCancellationRequested();
        // The library takes two file paths with the same password. Only ephemeral,
        // re-encrypted PKCS#12s go to disk. No password is written or passed to a process.
        var dir = Directory.CreateTempSubdirectory("BlackPearl-sign-");
        try
        {
            var author = Path.Combine(dir.FullName, "author.p12");
            var distributor = Path.Combine(dir.FullName, "distributor.p12");
            var path = Path.Combine(dir.FullName, "BlackPearl.wgt");
            await File.WriteAllBytesAsync(author, keys.Author, ct);
            await File.WriteAllBytesAsync(distributor, keys.Distributor, ct);
            await File.WriteAllBytesAsync(path, bytes, ct);
            await TizenWgtSigner.ReSignWgtWithCertsInPlace(path, author, distributor, keys.Password);
            var signed = await File.ReadAllBytesAsync(path, ct);
            using var zip = new ZipArchive(new MemoryStream(signed), ZipArchiveMode.Read);
            using var original = new ZipArchive(new MemoryStream(bytes), ZipArchiveMode.Read);
            if (signed.Length > 32 * 1024 * 1024 || zip.Entries.Count != original.Entries.Count + 2) throw new InvalidDataException();
            foreach (var file in original.Entries)
            {
                using var before = file.Open();
                using var after = zip.GetEntry(file.FullName)!.Open();
                if (!SHA256.HashData(before).SequenceEqual(SHA256.HashData(after))) throw new InvalidDataException();
            }
            VerifySignature(zip, "author-signature.xml", AuthorId);
            VerifySignature(zip, "signature1.xml", Read(keys.Distributor, keys.Password, keys.Password, DeviceId).Id);
            return signed;
        }
        finally { dir.Delete(true); }
    }
    // Check each signature against the supplied leaf and every packaged file against
    // its reference. Device eligibility and Samsung trust are checked by the TV.
    private static void VerifySignature(ZipArchive zip, string name, string expected)
    {
        using var stream = zip.GetEntry(name)!.Open();
        var doc = new XmlDocument { PreserveWhitespace = true, XmlResolver = null };
        doc.Load(stream);
        var nodes = new XmlNamespaceManager(doc.NameTable);
        nodes.AddNamespace("ds", SignedXml.XmlDsigNamespaceUrl);
        var root = doc.DocumentElement!;
        var info = root.SelectSingleNode("ds:SignedInfo", nodes)!;
        byte[] Read(string query) => Convert.FromBase64String(root.SelectSingleNode(query, nodes)!.InnerText);
        using var leaf = X509CertificateLoader.LoadCertificate(Read("ds:KeyInfo/ds:X509Data/ds:X509Certificate"));
        if (leaf.GetCertHashString(HashAlgorithmName.SHA256) != expected) throw new InvalidDataException();
        var canonical = new XmlDsigExcC14NTransform();
        var signed = new XmlDocument { PreserveWhitespace = true };
        signed.LoadXml(info.OuterXml);
        canonical.LoadInput(signed);
        using var data = (Stream)canonical.GetOutput(typeof(Stream));
        using var key = leaf.GetRSAPublicKey()!;
        if (!key.VerifyData(data, Read("ds:SignatureValue"), HashAlgorithmName.SHA512, RSASignaturePadding.Pkcs1))
            throw new InvalidDataException();
        var digests = info.SelectNodes("ds:Reference", nodes)!.Cast<XmlElement>()
            .ToDictionary(e => e.GetAttribute("URI"), e => e["DigestValue"]!.InnerText);
        foreach (var entry in zip.Entries)
        {
            if (entry.Name == "signature1.xml" || entry.Name == name) continue;
            using var file = entry.Open();
            if (digests[entry.Name] != Convert.ToBase64String(SHA512.HashData(file))) throw new InvalidDataException();
        }
    }
}
