using System.Net;

namespace BlackPearl.Core;

// GitHub's latest asset URL resolves to a tag, then to a short-lived URL at its
// release CDN. Only the official feed may follow this route. The signed offer
// still authenticates the version, package name and portable archive.
internal sealed class TvUpdateFeed(HttpClient http, string publisher)
{
    internal static readonly TvUpdateFeed Official = new(new HttpClient(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(60), MaxResponseContentBufferSize = 32 * 1024 * 1024 }, TvSetup.Publisher);

    private const string Releases = "https://github.com/Svovoniks/BlackPearlTizen/releases/";
    private const string Tagged = Releases + "download/v";
    private const string Manifest = "/portable.json";
    internal const string Portable = Releases + "latest/download" + Manifest;
    // Numeric repository ID in GitHub's release asset URLs.
    private const string AssetPrefix = "/github-production-release-asset/1512847295/";

    public async Task<TvRelease> Offer(string host, CancellationToken ct)
    {
        var (metadata, tag) = await Read(new Uri(Portable), 65536, ct);
        var offer = TvRelease.Verify(metadata, publisher, host);
        if (tag != null && tag != offer.Version) throw new InvalidDataException("Release tag and TV version differ.");
        return offer;
    }

    public async Task<byte[]> Archive(TvRelease offer, CancellationToken ct)
    {
        // A new release can become latest while we're downloading.
        var path = new Uri(Tagged + offer.Version + "/" + offer.Package);
        var (download, _) = await Read(path, 32 * 1024 * 1024, ct);
        offer.ValidatePortable(download);
        return download;
    }

    private async Task<(byte[] Data, string? Tag)> Read(Uri path, int limit, CancellationToken ct)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromSeconds(60));
        var token = timeout.Token;
        string? tag = null;
        while (true)
        {
            using var response = await http.GetAsync(path, HttpCompletionOption.ResponseHeadersRead, token);
            if (response.StatusCode is HttpStatusCode.MovedPermanently or HttpStatusCode.Found
                or HttpStatusCode.SeeOther or HttpStatusCode.TemporaryRedirect or HttpStatusCode.PermanentRedirect)
            {
                var next = response.Headers.Location;
                if (next is not { IsAbsoluteUri: true, Scheme: "https", IsDefaultPort: true, UserInfo: "", Fragment: "" })
                    throw new InvalidDataException("Invalid release redirect.");
                if (path.AbsoluteUri == Portable && next.AbsoluteUri.StartsWith(Tagged, StringComparison.Ordinal) &&
                    next.AbsoluteUri.EndsWith(Manifest, StringComparison.Ordinal))
                {
                    tag = TvRelease.ParseVersion(next.AbsoluteUri[Tagged.Length..^Manifest.Length]).ToString(3);
                }
                else if (path.Host != "github.com" || next.Host != "release-assets.githubusercontent.com" ||
                    !next.AbsolutePath.StartsWith(AssetPrefix, StringComparison.Ordinal))
                {
                    throw new InvalidDataException("Unexpected release redirect.");
                }
                path = next;
                continue;
            }
            response.EnsureSuccessStatusCode();
            await using var input = await response.Content.ReadAsStreamAsync(token);
            return (await ReadBounded(input, limit, token), tag);
        }
    }

    private static async Task<byte[]> ReadBounded(Stream input, int limit, CancellationToken token)
    {
        using var buffer = new MemoryStream();
        var block = new byte[32768];
        int n;
        while ((n = await input.ReadAsync(block, token)) > 0)
        {
            if (buffer.Length + n > limit) throw new InvalidDataException("Feed file too large.");
            buffer.Write(block, 0, n);
        }
        return buffer.ToArray();
    }
}
