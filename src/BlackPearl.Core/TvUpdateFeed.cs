using System.Net;

namespace BlackPearl.Core;

// GitHub's latest asset URL resolves to a tag, then to a short-lived URL at its
// release CDN. Only the official feed may follow this route. The signed offer
// still authenticates the version, package name and decrypted widget.
internal sealed class TvUpdateFeed(HttpClient http, Uri feed)
{
    internal static readonly HttpClient Downloads = new(new HttpClientHandler { AllowAutoRedirect = false, UseCookies = false })
        { Timeout = TimeSpan.FromSeconds(60), MaxResponseContentBufferSize = 32 * 1024 * 1024 };

    private const string Releases = "https://github.com/Svovoniks/BlackPearlTizen/releases/";
    internal const string Latest = Releases + "latest/download/manifest.json";
    internal const string Previous = "https://raw.githubusercontent.com/Svovoniks/BlackPearlTizen/tv-feed/manifest.json";
    private const string Tagged = Releases + "download/v";
    internal const string Portable = Releases + "latest/download/portable.json";
    private string Manifest => feed.AbsoluteUri == Portable ? "/portable.json" : "/manifest.json";
    // Numeric repository ID in GitHub's release asset URLs.
    private const string AssetPrefix = "/github-production-release-asset/1512847295/";
    private bool GitHub => feed.AbsoluteUri is Latest or Previous or Portable;

    public async Task<TvRelease> Offer(string publicKey, string channel, string host, CancellationToken ct)
    {
        var (metadata, tag) = await Read(feed.AbsoluteUri == Previous ? new Uri(Latest) : feed, 65536, ct);
        var offer = TvRelease.Verify(metadata, publicKey, channel, host);
        if (tag != null && tag != offer.Version) throw new InvalidDataException("Release tag and TV version differ.");
        return offer;
    }

    public async Task<byte[]> Widget(TvRelease offer, string? feedKey, CancellationToken ct)
    {
        // A new release can become latest while we're downloading. Always fetch
        // the package for the version we already verified.
        var path = GitHub ? new Uri(Tagged + offer.Version + "/" + offer.Package) : new Uri(feed, offer.Package);
        var (download, _) = await Read(path, 32 * 1024 * 1024 + (offer.Encrypted ? 28 : 0), ct);
        return offer.OpenPackage(download, feedKey);
    }

    private async Task<(byte[] Data, string? Tag)> Read(Uri path, int limit, CancellationToken ct)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        timeout.CancelAfter(TimeSpan.FromSeconds(60));
        var token = timeout.Token;
        if (path.IsFile)
        {
            await using var file = File.OpenRead(path.LocalPath);
            return (await ReadBounded(file, limit, token), null);
        }

        string? tag = null;
        while (true)
        {
            using var response = await http.GetAsync(path, HttpCompletionOption.ResponseHeadersRead, token);
            if (GitHub && response.StatusCode is HttpStatusCode.MovedPermanently or HttpStatusCode.Found
                or HttpStatusCode.SeeOther or HttpStatusCode.TemporaryRedirect or HttpStatusCode.PermanentRedirect)
            {
                var next = response.Headers.Location;
                if (next is not { IsAbsoluteUri: true, Scheme: "https", IsDefaultPort: true, UserInfo: "", Fragment: "" })
                    throw new InvalidDataException("Invalid release redirect.");
                if (path.AbsoluteUri is Latest or Portable && next.AbsoluteUri.StartsWith(Tagged, StringComparison.Ordinal) &&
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
