using TizenSdb.SdbClient;
using System.IO.Compression;
using System.Security.Cryptography;
using System.Text.Json;
using BlackPearl.Core;

static class TvReleaseFixture
{
    public static async Task Run(Action<bool, string> check)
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
            catch (Exception e) when (e is InvalidDataException or CryptographicException) { return true; }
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

        var readKey = RandomNumberGenerator.GetBytes(32);
        var encoded = Convert.ToBase64String(readKey);
        var enrollment = new PhoneRemoteHost.TvEnrollment("192.168.1.2", "https://example.org/manifest.json", pem,
            "private", Transport: "builtin", FeedKey: encoded);
        check(enrollment.BuiltIn && Refused(() => _ = (enrollment with { Transport = null }).BuiltIn)
            && Refused(() => _ = (enrollment with { FeedKey = null }).BuiltIn)
            && Refused(() => _ = (enrollment with { Tizen = "tizen" }).BuiltIn)
            && !(enrollment with { Transport = null, FeedKey = null, Tizen = "tizen", Sdb = "sdb" }).BuiltIn,
            "only explicit built-in enrollment selects private delivery and SDK profiles remain separate");

        var encrypted = offer with { Encrypted = true, Package = offer.Package + ".enc", MinHost = "0.3.196" };
        var release = TvRelease.Verify(Sign(encrypted), pem, "private", "0.3.196");
        var blob = new byte[bytes.Length + 28];
        RandomNumberGenerator.Fill(blob.AsSpan(0, 12));
        using (var cipher = new AesGcm(readKey, 16))
            cipher.Encrypt(blob.AsSpan(0, 12), bytes, blob.AsSpan(28), blob.AsSpan(12, 16));
        check(release.OpenPackage(blob, encoded).SequenceEqual(bytes) &&
            Refused(() => release.OpenPackage(blob, null)) &&
            Refused(() => release.OpenPackage(blob, Convert.ToBase64String(new byte[32]))) &&
            Refused(() => verified.OpenPackage(bytes, encoded)) &&
            Refused(() => (release with { Sha256 = new string('0', 64) }).OpenPackage(blob, encoded)) &&
            Refused(() => TvRelease.Verify(Sign(encrypted with { Package = offer.Package }), pem, "private", "0.3.196")),
            "the private widget requires both the read key and the signed plaintext digest with no plaintext fallback");
        blob[^1] ^= 1;
        check(Refused(() => release.OpenPackage(blob, encoded)) && Refused(() => release.OpenPackage(blob[..12], encoded)),
            "changed or truncated encrypted widgets fail authentication");

        var device = new TvDevice();
        Task<bool> Install(bool idle) => PhoneRemoteHost.InstallPrivateWidget(device, bytes,
            () => Task.FromResult(idle && device.Staged.SequenceEqual(bytes)), CancellationToken.None);
        check(!await Install(false) && device.Installs == 0, "a busy TV gets no install request");
        check(await Install(true) && device.Installs == 1, "an idle TV receives one in-place install of the staged widget");
        device.Reply = $"app_id[{TvRelease.Id}] installing[22]\r\napp_id[{TvRelease.Id}] install completed\r\ncmd_ret:0\r\n";
        check(await Install(true), "the TV can acknowledge the exact app in its installation log");
        device.Directory = "/home/owner/share/tmp/sdk_tools";
        check(await Install(true), "a TV can select its supported SDK staging directory");
        device.Directory = "/other";
        try { await Install(true); check(false, "expected unsupported staging directory rejection"); }
        catch (IOException) { check(true, "an unknown device path cannot become an installation argument"); }
        device.Directory = "/opt/usr/apps/tmp";
        foreach (var reply in new[] { "", "installing[100]", "install completed\ninstall failed", "install completed[other]",
            "app_id[other] install completed", $"app_id[{TvRelease.Id}] install failed[118]\ncmd_ret:0",
            $"app_id[{TvRelease.Id}] install completed\ncmd_ret:1" })
        {
            device.Reply = reply;
            try { await Install(true); check(false, "expected install rejection"); }
            catch (IOException) { check(true, "a missing or failed TV response cannot count as success"); }
        }
        using var cancel = new CancellationTokenSource();
        var count = device.Installs;
        try
        {
            await PhoneRemoteHost.InstallPrivateWidget(device, bytes, () =>
            {
                cancel.Cancel();
                return Task.FromResult(true);
            }, cancel.Token);
            check(false, "expected cancellation");
        }
        catch (OperationCanceledException) { check(count == device.Installs, "cancellation prevents installation"); }
    }

    private sealed class TvDevice : ISdbDevice
    {
        public string DeviceId => "fixture";
        public byte[] Staged = [];
        public int Installs;
        public string Directory = "/opt/usr/apps/tmp";
        public string Reply = "install completed\r\n";
        public Task ConnectAsync(CancellationToken ct) { Staged = []; return Task.CompletedTask; }
        public Task PushAsync(Stream stream, string path, IProgress<double>? progress, CancellationToken ct)
        {
            if (path != Directory + "/BlackPearl.wgt") throw new InvalidOperationException();
            using var buffer = new MemoryStream();
            stream.CopyTo(buffer);
            Staged = buffer.ToArray();
            return Task.CompletedTask;
        }
        public Task<string> ShellCommandAsync(string command, CancellationToken ct)
        {
            if (command != "0 vd_appinstall BPearlTV01.BlackPearl " + Directory + "/BlackPearl.wgt")
                throw new InvalidOperationException();
            Installs++;
            return Task.FromResult(Reply);
        }
        public Task DisconnectAsync() => Task.CompletedTask;
        public ValueTask DisposeAsync() => ValueTask.CompletedTask;
        public Task<SdbChannel> OpenAsync(string service, CancellationToken ct) => throw new NotSupportedException();
        public Task<int> ShellCommandAsync(string command, Stream output, CancellationToken ct) => throw new NotSupportedException();
        public Task<Dictionary<string, string>> CapabilityAsync(CancellationToken ct) =>
            Task.FromResult(new Dictionary<string, string> { ["sdk_toolpath"] = Directory });
        public Task PullAsync(string path, Stream stream, IProgress<double>? progress, CancellationToken ct) => throw new NotSupportedException();
        public Task<IAsyncDisposable> ForwardAsync(int local, int remote, CancellationToken ct) => throw new NotSupportedException();
        public Task<IReadOnlyList<SdbVerbProbeResult>> ProbeShellVerbsAsync(IEnumerable<string>? commands, CancellationToken ct) => throw new NotSupportedException();
        public Task<string> RemoveStagedPackagesAsync(CancellationToken ct) => throw new NotSupportedException();
    }
}
