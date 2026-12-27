using TizenSdb.SdbClient;

namespace BlackPearl.Core;

// Also compiled into the GPUI Windows install helper. Keep the device-side request
// and the conditions for accepting an install identical between both hosts.
public sealed partial class PhoneRemoteHost
{
    internal static async Task<bool> InstallPrivateWidget(ISdbDevice tv, byte[] widget, Func<Task<bool>> prepare, CancellationToken ct, string? expectedDevice = null)
    {
        using var timeout = CancellationTokenSource.CreateLinkedTokenSource(ct);
        var token = timeout.Token;
        try
        {
            timeout.CancelAfter(TimeSpan.FromSeconds(60));
            await tv.ConnectAsync(token);
            // Samsung TV web-widget staging area. Only a fixed BlackPearl installation request
            // can be sent, regardless of feed, settings or device-provided strings.
            var capabilities = await tv.CapabilityAsync(token);
            if (expectedDevice != null && await TvSetup.DeviceId(tv, capabilities, token) != expectedDevice)
                throw new TvSetupException("A different TV answered at this address. Reconnect the original TV.");
            var path = capabilities.GetValueOrDefault("sdk_toolpath")?.TrimEnd('\r', '\0') switch
            {
                "/opt/usr/apps/tmp" => "/opt/usr/apps/tmp/BlackPearl.wgt",
                "/home/owner/share/tmp/sdk_tools" => "/home/owner/share/tmp/sdk_tools/BlackPearl.wgt",
                _ => throw new IOException("Unknown TV staging directory.")
            };
            using var input = new MemoryStream(widget, writable: false);
            await tv.PushAsync(input, path, ct: token);
            timeout.CancelAfter(TimeSpan.FromSeconds(60));
            if (!await prepare()) return false;
            token.ThrowIfCancellationRequested();
            var log = await tv.ShellCommandAsync("0 vd_appinstall " + TvRelease.Id + " " + path, token);
            // cmd_ret:0 alone can accompany a failed installation.
            var lines = log.TrimEnd('\0').Split(['\r', '\n'], StringSplitOptions.TrimEntries);
            if (log.Contains("fail", StringComparison.OrdinalIgnoreCase) ||
                log.Contains("error", StringComparison.OrdinalIgnoreCase) ||
                lines.Any(line => line.StartsWith("cmd_ret:", StringComparison.OrdinalIgnoreCase) && line != "cmd_ret:0") ||
                !lines.Any(line => line == $"app_id[{TvRelease.Id}] install completed" ||
                    line == "install completed" || line == $"install completed[{TvRelease.Id}]"))
                throw new IOException("No TV installation confirmation.");
            return true;
        }
        catch (OperationCanceledException) when (!ct.IsCancellationRequested) { throw new TimeoutException(); }
    }
}
