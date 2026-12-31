using System.Formats.Asn1;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text.Json;
using BlackPearl.Core;

internal static class TvLocalFixture
{
    private sealed class FixtureProtection : ITvKeyProtection
    {
        public int Reads;
        public Action? Reading, Writing;
        private readonly byte[] key = RandomNumberGenerator.GetBytes(32);
        public byte[] Protect(byte[] data, byte[] binding)
        {
            Writing?.Invoke();
            var buffer = new byte[data.Length + 28];
            RandomNumberGenerator.Fill(buffer.AsSpan(0, 12));
            using var aes = new AesGcm(key, 16);
            aes.Encrypt(buffer.AsSpan(0, 12), data, buffer.AsSpan(28), buffer.AsSpan(12, 16), binding);
            return buffer;
        }
        public byte[] Unprotect(byte[] data, byte[] binding)
        {
            Reading?.Invoke();
            Interlocked.Increment(ref Reads);
            var buffer = new byte[data.Length - 28];
            using var aes = new AesGcm(key, 16);
            aes.Decrypt(data.AsSpan(0, 12), data.AsSpan(28), data.AsSpan(12, 16), buffer, binding);
            return buffer;
        }
    }

    private sealed class Store(params PairedPhone[] initial) : IPairedPhoneStore
    {
        private PairedPhone[] saved = initial;
        public IReadOnlyList<PairedPhone> Load() => saved;
        public void Save(IReadOnlyList<PairedPhone> phones) => saved = phones.ToArray();
    }

    private static async Task CheckHostRestart(Action<bool, string> check, string folder, PairedPhone tv, FixtureProtection vault)
    {
        var removed = new PairedPhone(PhoneRemoteProtocol.NewHex(16), "Removed", PhoneRemoteProtocol.NewHex(32), Wire.Now, Wire.Now);
        var other = removed with { Id = PhoneRemoteProtocol.NewHex(16), Name = "Other", Secret = PhoneRemoteProtocol.NewHex(32) };
        var store = new Store(tv, removed, other);
        var options = new PhoneRemoteOptions
        {
            Store = store, HostKey = PersistentRooms.NewKey(), Server = "http://127.0.0.1:1", PcName = "Test", AppVersion = "1.0.0",
            TvUpdateDirectory = folder, TvProtection = vault
        };
        var timeout = TimeSpan.FromSeconds(10);
        var reading = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using var releaseRead = new ManualResetEventSlim();
        vault.Reading = () => { reading.TrySetResult(); releaseRead.Wait(timeout + timeout); };
        using var first = new PhoneRemoteHost(options);
        await reading.Task.WaitAsync(timeout);
        PhoneRemoteHost next;
        try
        {
            // Removing a phone must persist even while the TV worker is busy with Windows key protection.
            await Task.Run(() => first.Forget(removed.Id)).WaitAsync(timeout);
            first.Dispose();
            next = new PhoneRemoteHost(options);
        }
        finally { releaseRead.Set(); }
        using var second = next;
        await Task.WhenAll(first.TvSettingsLoaded, second.TvSettingsLoaded).WaitAsync(timeout);
        vault.Reading = null;
        second.AllowTvControl(other.Id, true);
        check(!second.Phones.Any(p => p.Id == removed.Id) && !store.Load().Any(p => p.Id == removed.Id) &&
            store.Load().Any(p => p.Id == other.Id && p.ControlTv), "a host restart during profile loading preserves phone revocation");

        var writing = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using var releaseWrite = new ManualResetEventSlim();
        vault.Writing = () => { writing.TrySetResult(); releaseWrite.Wait(timeout + timeout); };
        var toggle = second.EnableTvUpdatesAsync(tv.Id, true);
        await writing.Task.WaitAsync(timeout);
        second.Dispose();
        using var replacement = new PhoneRemoteHost(options);
        releaseWrite.Set();
        bool cancelled = false;
        try { await toggle.WaitAsync(timeout); }
        catch (OperationCanceledException) { cancelled = true; }
        await replacement.TvSettingsLoaded.WaitAsync(timeout);
        vault.Writing = null;
        using var reopened = new PhoneRemoteHost(options);
        await reopened.TvSettingsLoaded.WaitAsync(timeout);
        check(cancelled && replacement.TvInfo(tv.Id) is { Local: true, Automatic: false } &&
            reopened.TvInfo(tv.Id) is { Local: true, Automatic: false },
            "a replaced host cannot commit a pending toggle behind the new host's displayed preference");
    }

    private static async Task CheckSettings(Action<bool, string> check)
    {
        var temp = Directory.CreateTempSubdirectory("tv-settings-");
        try
        {
            var tv = new PairedPhone(PhoneRemoteProtocol.NewHex(16), "Display", PhoneRemoteProtocol.NewHex(32), Wire.Now, Wire.Now, true);
            var id = tv.Id;
            var legacy = Path.Combine(temp.FullName, id + ".json");
            File.WriteAllText(legacy, "unreadable old settings");
            var vault = new FixtureProtection();
            var enrollment = new TvLocalSettings("192.168.1.25", "SAMPLEDISPLAY", "fixture", false);
            var binding = SHA256.HashData(System.Text.Encoding.UTF8.GetBytes("BlackPearl TV profile v1 paired-" + id));
            File.WriteAllBytes(Path.Combine(temp.FullName, id + ".local"), vault.Protect(JsonSerializer.SerializeToUtf8Bytes(enrollment), binding));
            using var remote = new PhoneRemoteHost(new()
            {
                Store = new Store(tv), HostKey = PersistentRooms.NewKey(), Server = "http://127.0.0.1:1", PcName = "Test", AppVersion = "1.0.0",
                TvUpdateDirectory = temp.FullName, TvProtection = vault
            });
            await remote.TvSettingsLoaded;
            check(Enumerable.Range(0, 5).All(_ => remote.TvInfo(id) is { Local: true, Automatic: false }) && vault.Reads == 1,
                "repeated Profile renders use the enrollment snapshot without disk reads or unprotect calls");
            await remote.EnableTvUpdatesAsync(id, true);
            check(remote.TvInfo(id).Automatic && vault.Reads == 2, "automatic update preference refreshes the snapshot after saving");
            await remote.EnableTvUpdatesAsync(id, false);
            check(!remote.TvInfo(id).Automatic, "automatic updates can be turned off while offline");

            int attempts = 0;
            var missingAck = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
            await remote.ScheduleTvCheck(id, true, true, async request =>
            {
                check(!request.Manual, "automatic checks use the normal idle handshake");
                attempts++;
                check(!await remote.WaitForTvReady(id, missingAck.Task, () => true, default), "missing tv-ready defers installation");
            })!;
            Task Count(PhoneRemoteHost.TvCheck request) { attempts++; return Task.CompletedTask; }
            for (int i = 0; i < 5; i++)
                if (remote.ScheduleTvCheck(id, true, true, Count) is { } repeat) await repeat;
            check(attempts == 1, "repeated idle reports after a readiness timeout retain the download cooldown");
            remote.CheckTvUpdate(id);
            await remote.ScheduleTvCheck(id, false, false, request =>
            {
                check(request is { Manual: true, OfferOnly: true, Requested: null },
                    "a local offer check needs no idle time or install consent");
                return Count(request);
            })!;
            check(attempts == 2, "an explicit check can bypass a deferred update cooldown");
            await remote.EnableTvUpdatesAsync(id, true);
            check(remote.ScheduleTvCheck(id, false, true, Count) == null, "automatic updates still need full idle");
            remote.CheckTvUpdate(id);
            check(remote.ScheduleTvCheck(id, false, false, Count) == null, "a busy or older TV cannot skip idle for installation");
            await remote.ScheduleTvCheck(id, false, true, request =>
            {
                check(request is { Manual: true, OfferOnly: false }, "a pending manual check runs as soon as the TV library opens");
                return Count(request);
            })!;
            await remote.EnableTvUpdatesAsync(id, false);
            remote.Dispose();
            await CheckHostRestart(check, temp.FullName, tv, vault);
            check(new TvProfiles(temp.FullName, vault).LocalSettings(id) == enrollment &&
                File.ReadAllText(legacy) == "unreadable old settings",
                "the existing Manage TV settings survive restarts and the old settings file stays untouched");
        }
        finally { temp.Delete(true); }
    }

    internal static byte[] Archive(string? extra = null)
    {
        using var memory = new MemoryStream();
        using (var zip = new ZipArchive(memory, ZipArchiveMode.Create, true))
        {
            foreach (var name in new[] { "NOTICE.txt", "OFL.txt", "SourceSerif4.ttf", "config.xml", "icon.png", "index.html", "tv.css", "tv.js", extra })
            {
                if (name == null) continue;
                using var file = new StreamWriter(zip.CreateEntry(name).Open());
                file.Write(name == "config.xml" ? """<widget xmlns:tizen="http://tizen.org/ns/widgets" version="1.2.3"><tizen:application id="BPearlTV01.BlackPearl" package="BPearlTV01"/></widget>""" : name);
            }
        }
        return memory.ToArray();
    }

    internal static async Task Run(Action<bool, string> check)
    {
        await CheckSettings(check);
        const string samsungId = "2.0#SAMPLE1234567";
        check(TvSetup.ParseDeviceId("duid: 2.0#sample1234567\r\ncmd_ret:0\r\n") == samsungId, "Samsung device ID is distinct from the pairing code");
        using var ca = RSA.Create(2048);
        var root = new CertificateRequest("CN=Fixture CA", ca, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
        root.CertificateExtensions.Add(new X509BasicConstraintsExtension(true, false, 0, true));
        var now = DateTimeOffset.UtcNow;
        using var issuer = root.CreateSelfSigned(now.AddDays(-2), now.AddDays(10));
        byte[] Leaf(string name, string password, bool distributor)
        {
            using var rsa = RSA.Create(2048);
            var request = new CertificateRequest("CN=" + name, rsa, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
            if (distributor)
            {
                var names = new AsnWriter(AsnEncodingRules.DER);
                using (names.PushSequence())
                    foreach (var id in new[] { "ALTERNATE", samsungId })
                        names.WriteCharacterString(UniversalTagNumber.IA5String, "URN:tizen:deviceid=" + id, new Asn1Tag(TagClass.ContextSpecific, 6));
                request.CertificateExtensions.Add(new X509Extension("2.5.29.17", names.Encode(), false));
            }
            using var signed = request.Create(issuer, now.AddHours(-1), now.AddDays(2), RandomNumberGenerator.GetBytes(12));
            using var cert = signed.CopyWithPrivateKey(rsa);
            using var parent = X509CertificateLoader.LoadCertificate(issuer.RawData);
            return new X509Certificate2Collection { cert, parent }.Export(X509ContentType.Pkcs12, password)!;
        }
        var author = Leaf("Author", "one", false);
        var dist = Leaf("Distributor", "two", true);
        static bool Reject(Action action)
        {
            try { action(); return false; }
            catch (Exception e) when (e is TvSetupException or CryptographicException or InvalidDataException) { return true; }
        }
        check(Reject(() => TvSigningProfile.Import("WRONGTV", author, "one", dist, "two")) &&
            Reject(() => TvSigningProfile.Import(samsungId, dist, "two", author, "one")) &&
            Reject(() => TvSigningProfile.Import(samsungId, author, "bad", dist, "two")), "wrong device, swapped profiles and wrong passwords fail closed");
        var profile = TvSigningProfile.Import(samsungId, author, "one", dist, "two");
        var vault = new FixtureProtection();
        var blob = profile.Protect(vault, [1]);
        check(Reject(() => TvSigningProfile.Restore(samsungId, blob, vault, [2])), "a profile is bound to the device in protected storage");
        var saved = Directory.CreateTempSubdirectory("tv-saved-profile-");
        TvSigningProfile reopened;
        try
        {
            var tv = new PairedPhone(PhoneRemoteProtocol.NewHex(16), "Display", PhoneRemoteProtocol.NewHex(32), Wire.Now, Wire.Now, true);
            var target = new TvDeviceInfo("192.168.1.25", samsungId);
            var profiles = new TvProfiles(saved.FullName, vault);
            profiles.SaveProfile(target, profiles.Protect(target, profile), default);
            profiles.SaveSettings(tv.Id, TvProfiles.Enrollment(target, profile, null), default);
            File.WriteAllText(Path.Combine(saved.FullName, tv.Id + ".json"), "invalid old settings");
            using var host = new PhoneRemoteHost(new()
            {
                Store = new Store(tv), HostKey = PersistentRooms.NewKey(), Server = "http://127.0.0.1:1", PcName = "Test", AppVersion = "1.0.0",
                TvUpdateDirectory = saved.FullName, TvProtection = vault
            });
            await host.TvSettingsLoaded;
            reopened = host.SavedProfile(target) ?? throw new Exception("Missing saved profile");
            check(host.Phones.Single() == tv && host.TvInfo(tv.Id) is { Local: true, Automatic: false }
                && reopened.AuthorId == profile.AuthorId && reopened.DeviceId == target.DeviceId,
                "a paired TV reopens with the same credentials, signing identity and update setting");
        }
        finally { saved.Delete(true); }
        var dir = Directory.CreateTempSubdirectory("tv-backup-test-");
        try
        {
            const string password = "fixture-backup";
            reopened.BackUp(dir.FullName, password);
            var backup = dir.GetDirectories().Single();
            var copy = TvSigningProfile.Import(samsungId, File.ReadAllBytes(Path.Combine(backup.FullName, "author.p12")), password,
                File.ReadAllBytes(Path.Combine(backup.FullName, "distributor.p12")), password);
            check(copy.AuthorId == profile.AuthorId, "backups preserve the author identity and distributor coverage");
        }
        finally { dir.Delete(true); }

        var bytes = Archive();
        static string Digest(byte[] bytes) => Convert.ToHexString(SHA256.HashData(bytes));
        var offer = new TvRelease(TvRelease.Id, "portable", "1.2.3", "0.3.198", now.AddDays(2), "BlackPearl-1.2.3-portable.zip", Digest(bytes));
        using var publisher = RSA.Create(2048);
        var payload = JsonSerializer.SerializeToUtf8Bytes(offer);
        var manifest = JsonSerializer.SerializeToUtf8Bytes(new { payload, signature = publisher.SignData(payload, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1) });
        var pem = publisher.ExportSubjectPublicKeyInfoPem();
        var verified = TvRelease.Verify(manifest, pem, "0.3.198");
        var extraFile = Archive("extra.p12");
        check(Reject(() => TvRelease.Verify(manifest, TvSetup.Publisher, "0.3.198")) &&
            Reject(() => verified.ValidatePortable(bytes[..^1])) &&
            Reject(() => (verified with { Sha256 = Digest(extraFile) }).ValidatePortable(extraFile)) &&
            Reject(() => (verified with { Version = "1.2.4" }).ValidatePortable(bytes)), "the local signer refuses untrusted publishers, changed bytes, unexpected files and wrong identity");
        var signedWidget = await reopened.Sign(verified, bytes, CancellationToken.None);
        using var widget = new ZipArchive(new MemoryStream(signedWidget), ZipArchiveMode.Read);
        check(widget.Entries.Count == 10 && widget.GetEntry("author-signature.xml") != null && widget.GetEntry("signature1.xml") != null,
            "local signing verifies two Samsung signatures and preserves every TV file");
    }
}
