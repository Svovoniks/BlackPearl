using System.Net.Sockets;

namespace BlackPearl.Core;

public static class NetworkFailure
{
    /// <summary>A request that never reached the server: its name didn't resolve, no connection was made, the secure
    /// connection could not be set up, or it timed out. A server that answered, even with an error, did reach it.</summary>
    public static bool Unreached(Exception error)
    {
        for (Exception? e = error; e is not null; e = e.InnerException)
        {
            if (e is HttpRequestException { StatusCode: not null }) return false;
            if (e is HttpRequestException { HttpRequestError: HttpRequestError.NameResolutionError or HttpRequestError.ConnectionError or HttpRequestError.SecureConnectionError }
                or SocketException or TimeoutException) return true;
        }
        return false;
    }

    /// <summary>How a request failed to arrive, as fixed codes only: "ConnectionError/ConnectionRefused",
    /// "NameResolutionError/HostNotFound", "SecureConnectionError", "Timeout". Reports and the diagnostics log tell blocks
    /// apart by it: a network that blocks a name, one that refuses or drops connections to an address, and one that cuts
    /// the secure connection.</summary>
    public static string Describe(Exception error)
    {
        string? request = null, socket = null; var timeout = false;
        for (Exception? e = error; e is not null; e = e.InnerException)
        {
            if (e is HttpRequestException http && request is null && http.HttpRequestError != HttpRequestError.Unknown) request = http.HttpRequestError.ToString();
            if (e is SocketException s && socket is null) socket = s.SocketErrorCode.ToString();
            if (e is TimeoutException) timeout = true;
        }
        var parts = new[] { request, socket, timeout ? "Timeout" : null }.OfType<string>().ToArray();
        return parts.Length > 0 ? string.Join("/", parts) : error.GetType().Name;
    }
}
