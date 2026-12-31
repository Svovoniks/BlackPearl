using BlackPearl.Core;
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

    if (args is not ["--local"] || !OperatingSystem.IsWindows() ||
        Environment.GetEnvironmentVariable("LOCALAPPDATA") is not string root || !Path.IsPathFullyQualified(root))
        return 1;

    using var input = Console.OpenStandardInput();
    using var output = Console.OpenStandardOutput();
    Console.SetOut(TextWriter.Null); // Keep any dependency diagnostics out of the protocol.
    var folder = Path.Combine(root, "BlackPearlTV");
    using var reader = new StreamReader(input, new UTF8Encoding(false, true), detectEncodingFromByteOrderMarks: false);
    using var writer = new StreamWriter(output, new UTF8Encoding(false)) { AutoFlush = true, NewLine = "\n" };
    await new LocalTv(folder, new WindowsTvProtection(), reader, writer).Run();
    return 0;
}
catch (Exception) { return 1; }

[SupportedOSPlatform("windows")]
internal sealed class WindowsTvProtection : ITvKeyProtection
{
    public byte[] Protect(byte[] data, byte[] context) => ProtectedData.Protect(data, context, DataProtectionScope.CurrentUser);
    public byte[] Unprotect(byte[] data, byte[] context) => ProtectedData.Unprotect(data, context, DataProtectionScope.CurrentUser);
}
