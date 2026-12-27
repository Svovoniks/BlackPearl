using BlackPearl.Core;
using System.Buffers.Binary;
using System.Net;
using System.Runtime.Versioning;
using System.Security.Cryptography;
using System.Text;
using TizenSdb.SdbClient;

try
{
    if (args is ["--check-install"])
    {
        if (OperatingSystem.IsWindows()) await InstallCheck.Run(new WindowsTvProtection());
        return typeof(SdbTcpDevice).Assembly.GetName().Name == "TizenSdb.Core" ? 0 : 1;
    }

    if (!OperatingSystem.IsWindows() ||
        Environment.GetEnvironmentVariable("LOCALAPPDATA") is not string root || !Path.IsPathFullyQualified(root))
        return 1;

    using var input = Console.OpenStandardInput();
    using var output = Console.OpenStandardOutput();
    Console.SetOut(TextWriter.Null); // Keep any dependency diagnostics out of the protocol.
    var folder = Path.Combine(root, "BlackPearlTV");
    if (args is ["--local"])
    {
        using var reader = new StreamReader(input, new UTF8Encoding(false, true), detectEncodingFromByteOrderMarks: false);
        using var writer = new StreamWriter(output, new UTF8Encoding(false)) { AutoFlush = true, NewLine = "\n" };
        await new LocalTv(folder, new WindowsTvProtection(), reader, writer).Run();
        return 0;
    }

    // Existing private enrollments use the original binary protocol. The Rust
    // host verifies the signed offer and decrypted widget before handing it off.
    if (args is not [var address] || !IPAddress.TryParse(address, out var ip) || ip.ToString() != address ||
        ip.GetAddressBytes() is not ([10, _, _, _] or [192, 168, _, _] or [172, >= 16 and <= 31, _, _]))
        return 1;

    var header = new byte[4];
    await input.ReadExactlyAsync(header);
    var length = BinaryPrimitives.ReadInt32LittleEndian(header);
    if (length is <= 0 or > 32 * 1024 * 1024) return 1;
    var widget = new byte[length];
    await input.ReadExactlyAsync(widget);

    async Task<bool> Prepare()
    {
        await output.WriteAsync("STAGED"u8.ToArray());
        await output.FlushAsync();
        using var timeout = new CancellationTokenSource(TimeSpan.FromSeconds(10));
        var reply = new byte[7];
        await input.ReadExactlyAsync(reply, timeout.Token);
        return reply.AsSpan().SequenceEqual("INSTALL"u8);
    }

    SdbTcpDevice.KeyDirectory = Path.Combine(folder, "device-key");
    await using var tv = new SdbTcpDevice(ip);
    return await PhoneRemoteHost.InstallPrivateWidget(tv, widget, Prepare, CancellationToken.None) ? 0 : 1;
}
catch (TimeoutException) { return 2; }
catch (Exception) { return 1; }

[SupportedOSPlatform("windows")]
internal sealed class WindowsTvProtection : ITvKeyProtection
{
    public byte[] Protect(byte[] data, byte[] context) => ProtectedData.Protect(data, context, DataProtectionScope.CurrentUser);
    public byte[] Unprotect(byte[] data, byte[] context) => ProtectedData.Unprotect(data, context, DataProtectionScope.CurrentUser);
}
