using TizenSdb.SdbClient;
using System.Security.Cryptography;
using System.Text.Json;
using BlackPearl.Core;

static class TvReleaseFixture
{
    public static async Task Run(Action<bool, string> check)
    {
        using var key = RSA.Create(2048);
        var pem = key.ExportSubjectPublicKeyInfoPem();
        var bytes = TvLocalFixture.Archive();
        var offer = new TvRelease(TvRelease.Id, "portable", "1.2.3", "0.3.198", DateTimeOffset.UtcNow.AddDays(1),
            "BlackPearl-1.2.3-portable.zip", Convert.ToHexString(SHA256.HashData(bytes)));
        byte[] Sign(TvRelease release)
        {
            var payload = JsonSerializer.SerializeToUtf8Bytes(release);
            return JsonSerializer.SerializeToUtf8Bytes(new { payload, signature = key.SignData(payload, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1) });
        }
        var manifest = Sign(offer);
        var verified = TvRelease.Verify(manifest, pem, "0.3.198");
        verified.ValidatePortable(bytes);
        check(verified == offer, "the portable release matches the TV app, host and archive");
        bool Refused(TvRelease release, string host = "0.3.198")
        {
            try { TvRelease.Verify(Sign(release), pem, host); return false; }
            catch (InvalidDataException) { return true; }
        }
        check(Refused(offer with { Channel = "private" }) && Refused(offer with { Encrypted = true }) &&
            Refused(offer with { Package = "BlackPearl-1.2.3.wgt" }) &&
            Refused(offer with { Package = "BlackPearl-1.2.3.wgt.enc", Channel = "private", Encrypted = true }),
            "an authentic signature cannot enable a private feed or a pre-signed widget");
        check(Refused(offer, "0.3.197") && Refused(offer with { Expires = DateTimeOffset.UtcNow.AddDays(-1) }),
            "a TV release needs a compatible host and an unexpired offer");
        await CheckGitHub(check, manifest, pem, bytes);

        var device = new TvDevice();
        Task<bool> Install(bool idle) => PhoneRemoteHost.InstallWidget(device, bytes,
            () => Task.FromResult(idle && device.Staged.SequenceEqual(bytes)), CancellationToken.None, device.DeviceId);
        try
        {
            await PhoneRemoteHost.InstallWidget(device, bytes, () => Task.FromResult(true), CancellationToken.None, "OTHER-TV");
            check(false, "expected device ID mismatch");
        }
        catch (TvSetupException)
        {
            check(device.Staged.Length == 0 && device.Installs == 0, "a different TV at the same address receives no widget");
        }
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
            await PhoneRemoteHost.InstallWidget(device, bytes, () =>
            {
                cancel.Cancel();
                return Task.FromResult(true);
            }, cancel.Token, device.DeviceId);
            check(false, "expected cancellation");
        }
        catch (OperationCanceledException) { check(count == device.Installs, "cancellation prevents installation"); }
    }

    private static async Task CheckGitHub(Action<bool, string> check, byte[] signed, string pem, byte[] archive)
    {
        const string tag = "https://github.com/Svovoniks/BlackPearlTizen/releases/download/v1.2.3/";
        const string cdn = "https://release-assets.githubusercontent.com/github-production-release-asset/1512847295/fixture?token=test";
        const string package = "BlackPearl-1.2.3-portable.zip";
        const string latest = TvUpdateFeed.Portable;
        static HttpResponseMessage Redirect(string location) => new(System.Net.HttpStatusCode.Found)
            { Headers = { Location = new Uri(location, UriKind.RelativeOrAbsolute) } };
        static HttpResponseMessage Data(byte[] data) => new(System.Net.HttpStatusCode.OK) { Content = new ByteArrayContent(data) };
        async Task Download(params (string Path, HttpResponseMessage Result)[] responses)
        {
            var handler = new FeedHandler(responses);
            using var client = new HttpClient(handler);
            var feed = new TvUpdateFeed(client, pem);
            var offer = await feed.Offer("0.3.198", CancellationToken.None);
            var bytes = await feed.Archive(offer, CancellationToken.None);
            if (handler.Sent != responses.Length || !archive.SequenceEqual(bytes)) throw new Exception("Wrong TV download.");
        }
        await Download((latest, Redirect(tag + "portable.json")), (tag + "portable.json", Redirect(cdn)),
            (cdn, Data(signed)), (tag + package, Redirect(cdn + "2")), (cdn + "2", Data(archive)));
        check(true, "the portable archive downloads from the signed version's exact release tag");

        async Task Reject(string reason, params (string Path, HttpResponseMessage Result)[] responses)
        {
            try { await Download(responses); }
            catch (Exception e) when (e is InvalidDataException or HttpRequestException) { check(true, reason); return; }
            check(false, reason);
        }
        await Reject("a different release tag cannot provide a signed package",
            (latest, Redirect(tag.Replace("1.2.3", "1.2.4") + "portable.json")),
            (tag.Replace("1.2.3", "1.2.4") + "portable.json", Data(signed)));
        await Reject("a manifest over 64 KiB is refused", (latest, Data(new byte[65537])));
        await Reject("the asset CDN cannot redirect again", (latest, Redirect(cdn)), (cdn, Redirect(cdn)));
        await Reject("an asset cannot redirect back to latest", (latest, Data(signed)),
            (tag + package, Redirect(latest)));
        foreach (var target in new[] { tag.Replace("BlackPearlTizen", "Another") + "portable.json", tag + "manifest.json",
            cdn.Replace("https:", "http:"), cdn.Replace("1512847295", "123"), cdn.Replace(".com/", ".com.example.org/"),
            cdn.Replace(".com/", ".com:1234/"), cdn.Replace("https://", "https://name@"), cdn + "#fragment", "/elsewhere" })
            await Reject("a TV release redirect outside the allowlist is rejected",
                (latest, Redirect(target)));
    }

    private sealed class FeedHandler((string Path, HttpResponseMessage Result)[] replies) : HttpMessageHandler
    {
        public int Sent { get; private set; }
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken token)
        {
            if (Sent >= replies.Length || request.RequestUri!.AbsoluteUri != replies[Sent].Path)
                throw new InvalidOperationException("Unexpected TV release request");
            return Task.FromResult(replies[Sent++].Result);
        }
    }

    private sealed class TvDevice : ISdbDevice
    {
        public string DeviceId => "FIXTURE-TV";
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
            Task.FromResult(new Dictionary<string, string> { ["sdk_toolpath"] = Directory, ["duid"] = DeviceId });
        public Task PullAsync(string path, Stream stream, IProgress<double>? progress, CancellationToken ct) => throw new NotSupportedException();
        public Task<IAsyncDisposable> ForwardAsync(int local, int remote, CancellationToken ct) => throw new NotSupportedException();
        public Task<IReadOnlyList<SdbVerbProbeResult>> ProbeShellVerbsAsync(IEnumerable<string>? commands, CancellationToken ct) => throw new NotSupportedException();
        public Task<string> RemoveStagedPackagesAsync(CancellationToken ct) => throw new NotSupportedException();
    }
}
