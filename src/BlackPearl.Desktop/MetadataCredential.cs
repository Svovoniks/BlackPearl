using System.ComponentModel;
using System.IO;
using System.Runtime.InteropServices;
using System.Security.Cryptography;
using System.Text;

namespace BlackPearl.Desktop;

/// <summary>Stores the TMDB token, and other services' secrets, in the current Windows user's credential vault.</summary>
public static class MetadataCredential
{
    private static string Target(string directory, string app = "BlackPearl", string service = "TMDB") => app + "/" + service + "/" + Convert.ToHexString(
        SHA256.HashData(Encoding.UTF8.GetBytes(Path.GetFullPath(directory).TrimEnd('\\', '/').ToUpperInvariant())));
    // A key saved while the app was called Watchroom moves to the BlackPearl name the first time it is read.
    private static string FormerTarget(string directory) => Target(directory, "Watchroom");

    public static string Load(string directory)
    {
        if (Read(Target(directory)) is { } token) return token;
        if (Read(FormerTarget(directory)) is not { } former) return "";
        try { Save(directory, former); } catch (Exception ex) when (ex is Win32Exception or ArgumentException) { }
        return former;
    }
    private static string? Read(string target)
    {
        if (!CredRead(target, 1, 0, out var pointer))
        {
            var error = Marshal.GetLastWin32Error();
            if (error == 1168) return null; // No saved credential.
            throw new Win32Exception(error);
        }
        try
        {
            var credential = Marshal.PtrToStructure<Credential>(pointer);
            return Marshal.PtrToStringUni(credential.Blob, checked((int)credential.BlobSize / 2)) ?? "";
        }
        finally { CredFree(pointer); }
    }
    private static void Delete(string target)
    {
        if (!CredDelete(target, 1, 0) && Marshal.GetLastWin32Error() != 1168)
            throw new Win32Exception(Marshal.GetLastWin32Error());
    }

    public static void Save(string directory, string token)
    {
        token = token.Trim();
        var target = Target(directory);
        if (token.Length == 0) { Delete(target); Delete(FormerTarget(directory)); return; }
        if (Encoding.Unicode.GetByteCount(token) > 2560)
            throw new ArgumentException("The TMDB token is too long.");
        Write(target, token);
        Delete(FormerTarget(directory));
    }

    // Another service's secret for this library folder, such as the OpenSubtitles sign-in: "" when none is saved.
    public static string LoadSecret(string directory, string service) => Read(Target(directory, service: service)) ?? "";
    public static void SaveSecret(string directory, string service, string value)
    {
        var target = Target(directory, service: service);
        if (value.Length == 0) { Delete(target); return; }
        if (Encoding.Unicode.GetByteCount(value) > 2560) throw new ArgumentException("The saved value is too long.");
        Write(target, value);
    }

    private static void Write(string target, string token)
    {
        var pointer = Marshal.StringToCoTaskMemUni(token);
        try
        {
            var credential = new Credential { Type = 1, TargetName = target, BlobSize = (uint)Encoding.Unicode.GetByteCount(token),
                Blob = pointer, Persist = 2, UserName = "BlackPearl" };
            if (!CredWrite(ref credential, 0)) throw new Win32Exception(Marshal.GetLastWin32Error());
        }
        finally { Marshal.ZeroFreeCoTaskMemUnicode(pointer); }
    }

    [StructLayout(LayoutKind.Sequential, CharSet = CharSet.Unicode)]
    private struct Credential
    {
        public uint Flags, Type;
        public string? TargetName, Comment;
        public System.Runtime.InteropServices.ComTypes.FILETIME LastWritten;
        public uint BlobSize;
        public IntPtr Blob;
        public uint Persist, AttributeCount;
        public IntPtr Attributes;
        public string? TargetAlias, UserName;
    }

    [DllImport("advapi32.dll", EntryPoint = "CredReadW", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CredRead(string target, uint type, uint flags, out IntPtr credential);
    [DllImport("advapi32.dll", EntryPoint = "CredWriteW", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CredWrite(ref Credential credential, uint flags);
    [DllImport("advapi32.dll", EntryPoint = "CredDeleteW", CharSet = CharSet.Unicode, SetLastError = true)]
    [return: MarshalAs(UnmanagedType.Bool)]
    private static extern bool CredDelete(string target, uint type, uint flags);
    [DllImport("advapi32.dll")]
    private static extern void CredFree(IntPtr credential);
}
