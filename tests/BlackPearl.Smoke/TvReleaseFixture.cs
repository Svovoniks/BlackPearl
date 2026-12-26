using System.IO.Compression;
using System.Security.Cryptography;
using System.Text.Json;
using BlackPearl.Core;

static class TvReleaseFixture
{
    public static void Run(Action<bool, string> check)
    {
        using var key = RSA.Create(2048);
        var pem = key.ExportSubjectPublicKeyInfoPem();
        using var buffer = new MemoryStream();
        using (var archive = new ZipArchive(buffer, ZipArchiveMode.Create, true))
        {
            void Add(string name, string content)
            {
                using var file = new StreamWriter(archive.CreateEntry(name).Open());
                file.Write(content);
            }
            Add("config.xml", """<widget xmlns:tizen="http://tizen.org/ns/widgets" version="1.2.3"><tizen:application id="BPearlTV01.BlackPearl" package="BPearlTV01"/></widget>""");
            // The TV validates these signatures. The PC requires their presence.
            Add("author-signature.xml", "fixture");
            Add("signature1.xml", "fixture");
        }
        var bytes = buffer.ToArray();
        var offer = new TvRelease(TvRelease.Id, "private", "1.2.3", "0.3.195", DateTimeOffset.UtcNow.AddDays(1),
            "BlackPearl-1.2.3.wgt", Convert.ToHexString(SHA256.HashData(bytes)));
        byte[] Sign(TvRelease release)
        {
            var payload = JsonSerializer.SerializeToUtf8Bytes(release);
            return JsonSerializer.SerializeToUtf8Bytes(new { payload, signature = key.SignData(payload, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1) });
        }
        var manifest = Sign(offer);
        var verified = TvRelease.Verify(manifest, pem, "private", "0.3.195");
        verified.ValidatePackage(bytes);
        check(verified == offer, "the private release matches the TV app, host and package");
        static bool Refused(Action action)
        {
            try { action(); return false; }
            catch (InvalidDataException) { return true; }
        }
        using var other = RSA.Create(2048);
        check(Refused(() => TvRelease.Verify(manifest, other.ExportSubjectPublicKeyInfoPem(), "private", "0.3.195"))
            && Refused(() => TvRelease.Verify(manifest, pem, "other", "0.3.195"))
            && Refused(() => TvRelease.Verify(manifest, pem, "private", "0.3.194"))
            && Refused(() => TvRelease.Verify(Sign(offer with { Expires = DateTimeOffset.UtcNow.AddDays(-1) }), pem, "private", "0.3.195")),
            "a TV release needs the enrolled key, channel, compatible host and unexpired offer");
        check(Refused(() => verified.ValidatePackage(bytes[..^1])) &&
            Refused(() => (verified with { Version = "1.2.4" }).ValidatePackage(bytes)),
            "a changed widget or a different widget version prevents TV installation");
    }
}
