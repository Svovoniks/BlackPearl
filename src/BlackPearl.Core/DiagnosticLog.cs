using System.Text.Json;
using System.Threading.Channels;

namespace BlackPearl.Core;

// File work stays on one worker. Failed writes and full queues never stop playback.
public sealed class DiagnosticLog : IAsyncDisposable
{
    private sealed record Entry(string? Json, TaskCompletionSource? Flushed = null);
    private readonly Channel<Entry> entries = Channel.CreateBounded<Entry>(new BoundedChannelOptions(2048)
        { SingleReader = true, FullMode = BoundedChannelFullMode.Wait });
    private readonly Task writer;
    private readonly long maximumBytes;
    private readonly int retainedFiles;
    private long dropped;
    // The latest entries are also kept in memory, for crash reports; CrashReportPrivacy.Trail decides what of them may leave.
    public const int RecentCapacity = 256;
    private readonly string?[] recent = new string?[RecentCapacity];
    private long recentCount;
    public string DirectoryPath { get; }
    public DiagnosticLog(string directory, long maximumBytes = 5 * 1024 * 1024, int retainedFiles = 4)
    {
        DirectoryPath = Path.GetFullPath(directory);
        this.maximumBytes = Math.Max(1024, maximumBytes); this.retainedFiles = Math.Clamp(retainedFiles, 1, 10);
        writer = Task.Run(WriteAsync);
    }
    public void Record(string kind, object data)
    {
        try
        {
            var json = JsonSerializer.Serialize(new { kind, monoMs = Environment.TickCount64, utcMs = Wire.Now,
                process = Environment.ProcessId, dropped = Interlocked.Read(ref dropped), data }, Wire.Json);
            if (System.Text.Encoding.UTF8.GetByteCount(json) + 1 > maximumBytes) { Interlocked.Increment(ref dropped); return; }
            Volatile.Write(ref recent[(Interlocked.Increment(ref recentCount) - 1) % RecentCapacity], json);
            if (!entries.Writer.TryWrite(new(json))) Interlocked.Increment(ref dropped);
        }
        catch { Interlocked.Increment(ref dropped); }
    }
    // The latest entries recorded in this process, oldest first; two recorded at the same moment may swap places.
    public string[] Recent()
    {
        var end = Interlocked.Read(ref recentCount);
        var lines = new List<string>(RecentCapacity);
        for (var index = Math.Max(0, end - RecentCapacity); index < end; index++)
            if (Volatile.Read(ref recent[index % RecentCapacity]) is { } line) lines.Add(line);
        return lines.ToArray();
    }
    public async Task FlushAsync()
    {
        var marker = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        try { await entries.Writer.WriteAsync(new(null, marker)); await marker.Task; }
        catch (ChannelClosedException) { }
    }
    // Several processes write one log: windows of the same library, the phone host, the hourly episode check. Each
    // burst is written under a lock they share, to the end of the file as it is then, with the file opened for that
    // burst only. A handle kept open has its own place in the file, so two of them wrote over each other's lines, and
    // one that another process had rotated away went on writing into the rotated file.
    private async Task WriteAsync()
    {
        try
        {
            Directory.CreateDirectory(DirectoryPath);
            var path = Path.Combine(DirectoryPath, "diagnostics.jsonl");
            using var shared = new Mutex(false, @"Local\BlackPearl-log-" + Convert.ToHexString(
                System.Security.Cryptography.SHA256.HashData(System.Text.Encoding.UTF8.GetBytes(DirectoryPath.ToUpperInvariant())))[..32]);
            var retentionCheckedAt = 0L; // The first burst prunes, as starting did before.
            var burst = new List<Entry>();
            await foreach (var first in entries.Reader.ReadAllAsync())
            {
                burst.Clear(); burst.Add(first);
                while (burst.Count < 512 && entries.Reader.TryRead(out var next)) burst.Add(next);
                var prune = Wire.Now - retentionCheckedAt > (long)TimeSpan.FromHours(1).TotalMilliseconds;
                if (prune) retentionCheckedAt = Wire.Now;
                try { Write(shared, path, burst, prune); }
                catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { Interlocked.Add(ref dropped, burst.Count(entry => entry.Json is not null)); }
                finally { foreach (var entry in burst) entry.Flushed?.TrySetResult(); }
            }
        }
        catch { entries.Writer.TryComplete(); }
        finally
        {
            while (entries.Reader.TryRead(out var entry)) entry.Flushed?.TrySetResult();
        }
    }
    // Synchronous from taking the lock to letting it go: a mutex is let go on the thread that took it.
    private void Write(Mutex shared, string path, List<Entry> burst, bool prune)
    {
        bool locked;
        // A process that ended while holding it leaves it to the next one. One that holds it for long, such as a
        // process stopped in a debugger, costs this burst its place in line, not the burst itself.
        try { locked = shared.WaitOne(TimeSpan.FromSeconds(2)); }
        catch (AbandonedMutexException) { locked = true; }
        FileStream? stream = null;
        try
        {
            if (prune) PruneOldMetadata();
            FileStream Open() => new(path, FileMode.Append, FileAccess.Write, FileShare.ReadWrite | FileShare.Delete);
            stream = Open();
            foreach (var entry in burst)
            {
                if (entry.Json is null) continue;
                var bytes = System.Text.Encoding.UTF8.GetBytes(entry.Json + "\n");
                if (stream.Length > 0 && stream.Length + bytes.Length > maximumBytes)
                {
                    stream.Dispose(); stream = null;
                    for (var index = retainedFiles - 1; index >= 1; index--)
                    {
                        var from = index == 1 ? path : path + "." + (index - 1);
                        if (File.Exists(from)) File.Move(from, path + "." + index, overwrite: true);
                    }
                    if (retainedFiles == 1) File.Delete(path);
                    stream = Open();
                }
                stream.Write(bytes);
            }
            stream.Flush();
        }
        finally
        {
            stream?.Dispose();
            if (locked) shared.ReleaseMutex();
        }
    }
    private void PruneOldMetadata()
    {
        var cutoff = Wire.Now - (long)TmdbRetention.MaximumAge.TotalMilliseconds;
        // The live file and its rotations (diagnostics.jsonl.1, .2, ...).
        foreach (var file in new DirectoryInfo(DirectoryPath).EnumerateFiles("diagnostics.jsonl*")
            .Where(x => System.Text.RegularExpressions.Regex.IsMatch(x.Name, @"^diagnostics\.jsonl(?:\.\d+)?$")))
        {
            // Entries are appended in time order, so a file whose first entry is newer than the cutoff has nothing to expire.
            if (FirstEntryAt(file.FullName) is { } first && first > cutoff) continue;
            string[] lines;
            try { lines = File.ReadAllLines(file.FullName); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { continue; }
            var kept = new List<string>();
            foreach (var line in lines)
            {
                try
                {
                    using var json = JsonDocument.Parse(line); var root = json.RootElement;
                    if (root.TryGetProperty("kind", out var kind) && kind.GetString()?.StartsWith("metadata-", StringComparison.Ordinal) == true &&
                        root.TryGetProperty("utcMs", out var at) && at.TryGetInt64(out var timestamp) && timestamp <= cutoff) continue;
                }
                catch (JsonException) { }
                kept.Add(line);
            }
            if (kept.Count == lines.Length) continue;
            var temporary = file.FullName + ".retention.tmp";
            try { File.WriteAllLines(temporary, kept); File.Move(temporary, file.FullName, true); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
            finally { try { if (File.Exists(temporary)) File.Delete(temporary); } catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { } }
        }
    }
    private static long? FirstEntryAt(string path)
    {
        try
        {
            using var reader = new StreamReader(new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete));
            if (reader.ReadLine() is not { } line) return null;
            using var json = JsonDocument.Parse(line);
            return json.RootElement.TryGetProperty("utcMs", out var at) && at.TryGetInt64(out var timestamp) ? timestamp : null;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException or JsonException) { return null; }
    }
    public async ValueTask DisposeAsync() { entries.Writer.TryComplete(); await writer; }
}
