using System.IO;
using System.Net.Http;
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Text.RegularExpressions;
using BlackPearl.Core;
using Sentry;
using Sentry.Protocol;

namespace BlackPearl.Desktop;

// Errors, crashes, and timings of startup, playback and phone links go to Sentry when the build carries a DSN and the person has not
// turned crash reports off in Settings › Updates & about. Release builds get the DSN from CI (BLACKPEARL_DESKTOP_SENTRY_DSN
// at build time); BLACKPEARL_SENTRY_DSN sets one at run time, which reports as "development". Builds without either send
// nothing, so checks and local builds never report. CrashReportPrivacy (Core) decides what reports leave out.
// The switch is a file in the data folder, so it applies before the library opens and in the background processes.
// Program.Main starts this before any WPF type loads; nothing here may touch WPF.
public static class CrashReports
{
    private const string OffFile = "crash-reports-off", FileNamesFile = "crash-reports-file-names", LogOffFile = "crash-reports-log-off", CacheFolder = "crash-reports-cache";
    // The data folder; checks point it at a folder of their own.
    private static string? dataForCheck;
    private static string Data => dataForCheck ?? Program.DataDirectory;
    // Reports wait here, already scrubbed, while Sentry cannot be reached, and go out once it can. One folder per process kind,
    // since the phone host and the auto-download check run beside the app.
    private static string CacheDirectory => Path.Combine(Data, CacheFolder, process);
    // Deletes waiting reports (all of them, or those matching), keeping the folders the SDK writes to. A report the SDK is
    // sending at that moment stays locked; Gate drops it instead.
    private static void DeleteWaiting(Func<string, bool>? matching = null)
    {
        var folder = Path.Combine(Data, CacheFolder);
        if (!Directory.Exists(folder)) return;
        foreach (var file in Directory.EnumerateFiles(folder, "*.envelope", SearchOption.AllDirectories))
            try { if (matching is null || matching(File.ReadAllText(file))) File.Delete(file); }
            catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
    }
    // What a report carries when it names files (see MetadataFailed and MetadataRunEnded).
    private static bool NamesFiles(string envelope) => envelope.Contains("metadata-unmatched-files") || envelope.Contains("\"file\":");
    // What a report carries when it holds the app's log (WithTrail): Sentry's breadcrumbs, which are otherwise off.
    private static bool CarriesLog(string envelope) => envelope.Contains("\"breadcrumbs\":");
    // A report that may not go as it is: it names files with names turned off, or holds the log with the log turned off.
    private static bool Withheld(string envelope) => !FileNamesAllowed && NamesFiles(envelope) || !LogAllowed && CarriesLog(envelope);

    // The SDK's innermost network handler. Reports leave only through it, also those that waited on disk, so it is where
    // turning reports off takes effect at once: while they are off it answers as Sentry would without sending anything, and
    // the SDK then forgets the report. With file names turned off, a waiting report that names files is dropped the same way,
    // and with the app's log turned off, one that holds the log.
    // A request can wait a while for its connection (Windows retries a refused one for about two seconds), so the choice is
    // checked again once the connection opens: a request that may no longer go fails there, stays on disk, and is dropped by
    // the next attempt.
    private sealed class Gate() : DelegatingHandler(new SocketsHttpHandler
    {
        ConnectCallback = async (context, cancellationToken) =>
        {
            var socket = new System.Net.Sockets.Socket(System.Net.Sockets.SocketType.Stream, System.Net.Sockets.ProtocolType.Tcp) { NoDelay = true };
            try
            {
                await socket.ConnectAsync(context.DnsEndPoint, cancellationToken);
                if (await Drops(context.InitialRequestMessage, cancellationToken)) throw new HttpRequestException("This report may no longer be sent.");
                return new System.Net.Sockets.NetworkStream(socket, ownsSocket: true);
            }
            catch { socket.Dispose(); throw; }
        }
    })
    {
        protected override async Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            if (await Drops(request, cancellationToken)) return new HttpResponseMessage(System.Net.HttpStatusCode.OK) { RequestMessage = request, Content = new StringContent("{}") };
            return await base.SendAsync(request, cancellationToken);
        }
        private static async Task<bool> Drops(HttpRequestMessage request, CancellationToken cancellationToken) =>
            turnedOff || (!FileNamesAllowed || !LogAllowed) && request.Content is { } content && Withheld(await content.ReadAsStringAsync(cancellationToken));
    }
    private static readonly object gate = new();
    private static IDisposable? sdk;
    private static string process = "app";
    private static ITransactionTracer? startup, playback;
    private static ISpan? startupStage;
    private static volatile bool enabled;
    // Set only by Settings (SetAllowed), never by the process ending: what is still queued at exit is still sent.
    private static volatile bool turnedOff;

    private static readonly (string? Dsn, bool FromEnvironment) Source = FindDsn();
    private static (string?, bool) FindDsn()
    {
        if (AppEnvironment.Get("SENTRY_DSN") is { Length: > 0 } runtime) return (runtime, true);
        var bundled = typeof(CrashReports).Assembly.GetCustomAttributes<AssemblyMetadataAttribute>().FirstOrDefault(x => x.Key == "SentryDsn")?.Value;
        return (string.IsNullOrWhiteSpace(bundled) ? null : bundled.Trim(), false);
    }
    // This build can send reports at all.
    public static bool Available => Source.Dsn is not null;
    // The person's choice, stored beside the library; reports are on unless they turned them off.
    public static bool Allowed => !File.Exists(Path.Combine(Data, OffFile));
    public static bool Enabled => enabled;
    // Settings › Updates & about › Include names of files that weren't identified: off unless turned on, and only with reports on.
    public static bool FileNamesAllowed => File.Exists(Path.Combine(Data, FileNamesFile));
    public static void SetFileNamesAllowed(bool allowed)
    {
        // Settings sets the switch to its saved value as it opens, which is no change.
        if (allowed == FileNamesAllowed) return;
        var path = Path.Combine(Data, FileNamesFile);
        try
        {
            if (!allowed) { File.Delete(path); File.Delete(Path.Combine(Data, UnmatchedSentFile)); }
            else { Directory.CreateDirectory(Data); File.WriteAllText(path, "Crash reports include the names of files that weren't identified (Settings › Updates & about)."); }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
        // Waiting reports that name files are not sent once names are turned off.
        if (!allowed) DeleteWaiting(NamesFiles);
    }
    // Settings › Updates & about › Send the app's log: errors carry the diagnostics log's latest entries as breadcrumbs
    // (CrashReportPrivacy.Trail). On unless turned off, and only with reports on.
    public static bool LogAllowed => !File.Exists(Path.Combine(Data, LogOffFile));
    public static void SetLogAllowed(bool allowed)
    {
        if (allowed == LogAllowed) return;
        var path = Path.Combine(Data, LogOffFile);
        try
        {
            if (allowed) File.Delete(path);
            else { Directory.CreateDirectory(Data); File.WriteAllText(path, "Crash reports leave out the app's log (Settings › Updates & about)."); }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
        // Waiting reports that hold the log are not sent once it is turned off.
        if (!allowed) DeleteWaiting(CarriesLog);
    }

    // Starts reporting for this process (app, phone-host or follow-check). Disposing it sends what is still queued.
    [MethodImpl(MethodImplOptions.NoInlining)]
    public static IDisposable Start(string processKind)
    {
        process = processKind;
        if (Available && Allowed) Initialize(Source.Dsn!, AppEnvironment.Get("SENTRY_ENVIRONMENT") ?? (Source.FromEnvironment ? "development" : "production"));
        // Reports turned off: anything left waiting from before goes, if deleting it failed then.
        else if (!Allowed) DeleteWaiting();
        return new Finish();
    }
    private sealed class Finish : IDisposable
    {
        public void Dispose()
        {
            IDisposable? started;
            // The SDK leaves its session open when it closes, and the next run would report it as ended abnormally, so it is
            // ended here. With reports turned off the end doesn't leave (Gate), and whatever is left waiting is deleted.
            if (sdk is not null && sessions) try { SentrySdk.EndSession(); } catch (Exception) { }
            lock (gate) { started = sdk; sdk = null; enabled = false; startup = playback = null; startupStage = null; }
            try { started?.Dispose(); } catch (Exception) { }
            if (started is not null && turnedOff) DeleteWaiting();
            sessions = false; sessionLock?.Dispose(); sessionLock = null;
            // A check's data folder stays: a check that changes a switch after its reporting ended changes its own folder,
            // never the real library's.
            startedAs = null;
        }
    }

    // Settings › Updates & about › Send crash reports.
    public static void SetAllowed(bool allowed)
    {
        // Settings sets the switch to its saved value at every start (SendCrashReports' Checked handler), which is no change:
        // it must not touch what waits on disk.
        if (allowed == Allowed && allowed == enabled) return;
        var path = Path.Combine(Data, OffFile);
        try
        {
            if (allowed) File.Delete(path);
            else { Directory.CreateDirectory(Data); File.WriteAllText(path, "Crash reports are turned off in Settings › Updates & about."); }
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
        // Turned off, nothing more leaves (Gate), and reports still waiting for Sentry are deleted rather than sent later.
        if (!allowed) { turnedOff = true; enabled = false; HookMetadata(false); lock (gate) { startup = playback = null; startupStage = null; } DeleteWaiting(); return; }
        // Back on: what still waits is from before turning them off (a report being retried could not be deleted then), so it
        // goes before the gate opens. The running SDK then resumes as it was started; otherwise it starts now.
        // The open session's updates were dropped while reports were off, so it ends here and a new one counts the rest of
        // the run.
        if (sdk is not null && startedAs is { } running) { DeleteWaiting(); turnedOff = false; Initialize(running.Dsn, running.Environment); if (sessions) SentrySdk.StartSession(); }
        else { turnedOff = false; if (Available) Initialize(Source.Dsn!, AppEnvironment.Get("SENTRY_ENVIRONMENT") ?? (Source.FromEnvironment ? "development" : "production")); }
    }

    // Whether this process counts sessions (Initialize): the app's own process only, so the phone host and the episode check
    // beside it add none, and of two windows of the app only the first. They share the cache folder, where the SDK keeps the
    // open session so that the next run can report it as ended abnormally, and a second window's start would report the first
    // window's that way. The first window holds the lock file until it closes.
    private static bool sessions;
    private static FileStream? sessionLock;
    private static bool CountsSessions()
    {
        if (process != "app") return false;
        if (sessionLock is not null) return true;
        try
        {
            Directory.CreateDirectory(CacheDirectory);
            sessionLock = new FileStream(Path.Combine(CacheDirectory, "session.lock"), FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.None, 1, FileOptions.DeleteOnClose);
            return true;
        }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { return false; }
    }

    // A check's own reporting, into its own data folder (CrashReportCacheChecks), as the given process.
    internal static IDisposable StartForCheck(string dsn, string data, string processKind = "check")
    {
        dataForCheck = data; process = processKind; turnedOff = false;
        Initialize(dsn, "development");
        return new Finish();
    }

    private static (string Dsn, string Environment)? startedAs;
    private static void Initialize(string dsn, string environment)
    {
        lock (gate)
        {
            enabled = true; startedAs = (dsn, environment);
            if (sdk is not null) { HookMetadata(true); return; }
            var version = typeof(CrashReports).Assembly.GetName().Version;
            sdk = SentrySdk.Init(options =>
            {
                options.Dsn = dsn;
                options.Release = version is null ? null : $"blackpearl-desktop@{version.ToString(3)}";
                options.Environment = environment;
                options.IsGlobalModeEnabled = true;
                options.CacheDirectoryPath = CacheDirectory;
                // Waiting reports are sent in the background, never holding up startup.
                options.InitCacheFlushTimeout = TimeSpan.Zero;
                options.CreateHttpMessageHandler = () => new Gate();
                // Uncompressed, so Gate can tell a report that names files; reports are a few kilobytes.
                options.RequestBodyCompressionLevel = System.IO.Compression.CompressionLevel.NoCompression;
                CrashReportPrivacy.Apply(options);
                // Sessions (Sentry's release health) count the people using the app: how many use it each day and on which
                // version. Each carries a random id Sentry makes for this installation and keeps in the cache folder; errors
                // and traces still go without it (CrashReportPrivacy.Anonymize).
                options.AutoSessionTracking = sessions = CountsSessions();
                // Every trace while developing; a tenth of them from people's apps.
                options.TracesSampleRate = environment == "production" ? 0.1 : 1.0;
                // Every metadata run, so the share of titles left unmatched can be followed, and every phone link's setup and
                // stretches, which are few; others use the rate above.
                options.TracesSampler = context => context.TransactionContext.Name is MetadataRunName or PhoneConnectName or PhoneLinkName ? 1.0 : null;
                options.SetBeforeSend(evt => enabled ? WithTrail(CrashReportPrivacy.Scrub(evt)) : null);
                options.SetBeforeSendTransaction(transaction => enabled ? CrashReportPrivacy.Scrub(transaction) : null);
            });
            SentrySdk.ConfigureScope(scope => scope.SetTag("process", process));
            HookMetadata(true);
        }
    }

    // Errors and warnings carry what the app recorded in the minutes before, unless the log is turned off: the diagnostics
    // log's own entries, reduced by CrashReportPrivacy.Trail to their kinds, numbers and fixed codes. Breadcrumbs stay off
    // otherwise (CrashReportPrivacy.Apply), so these are the only ones. The list of unmatched files (Info) carries none.
    private static SentryEvent WithTrail(SentryEvent evt)
    {
        if (evt.Level is SentryLevel.Debug or SentryLevel.Info || !LogAllowed) return evt;
        foreach (var crumb in CrashReportPrivacy.Trail(PlaybackDiagnostics.Recent(), Wire.Now)) evt.AddBreadcrumb(crumb);
        return evt;
    }

    // A WPF error the app caught and showed in its "Something went wrong" notice.
    public static void CaptureUiError(Exception exception)
    {
        if (!enabled) return;
        exception.Data[Mechanism.HandledKey] = false;
        exception.Data[Mechanism.MechanismKey] = "Application.DispatcherUnhandledException";
        SentrySdk.CaptureException(exception);
    }

    // Startup, from crash reporting starting (shortly after the process does) to the library on screen. Each span covers
    // the time up to a stage the diagnostics log records: the window built, then loaded, then the library shown.
    public static void StartupBegan()
    {
        if (!enabled) return;
        startup = SentrySdk.StartTransaction("app.start", "app.start");
        startupStage = startup.StartChild("app.start.stage", "window");
    }
    public static void StartupStage(string stage)
    {
        var current = startup;
        if (current is null || startupStage is not { } span || span.Description != stage) return;
        span.Finish(SpanStatus.Ok);
        if (stage == "library") { startup = null; startupStage = null; current.Finish(SpanStatus.Ok); return; }
        startupStage = current.StartChild("app.start.stage", stage == "window" ? "loaded" : "library");
    }

    // Opening a video, from the request to the first picture. The caller keeps what this returns and passes it back if
    // it gives up before asking the player to play, so a later video's Playing never closes it.
    public static object? PlaybackOpening(string extension, string source)
    {
        if (!enabled) return null;
        var transaction = SentrySdk.StartTransaction("playback.open", "playback");
        transaction.SetTag("extension", Regex.IsMatch(extension, "^\\.[a-z0-9]{1,8}$", RegexOptions.IgnoreCase) ? extension.ToLowerInvariant() : "other");
        transaction.SetTag("source", source);
        Interlocked.Exchange(ref playback, transaction)?.Finish(SpanStatus.Cancelled);
        return transaction;
    }
    public static void PlaybackAbandoned(object? opening)
    {
        if (opening is ITransactionTracer transaction && Interlocked.CompareExchange(ref playback, null, transaction) == transaction) transaction.Finish(SpanStatus.Cancelled);
    }
    public static void PlaybackPlaying() => Interlocked.Exchange(ref playback, null)?.Finish(SpanStatus.Ok);
    // The player's error ends whichever open is current; a failed load passes the open it started.
    public static void PlaybackFailed(object? opening = null)
    {
        if (opening is null) Interlocked.Exchange(ref playback, null)?.Finish(SpanStatus.InternalError);
        else if (opening is ITransactionTracer transaction && Interlocked.CompareExchange(ref playback, null, transaction) == transaction) transaction.Finish(SpanStatus.InternalError);
    }

    // Metadata: provider failures as warnings, and one trace per run with what it looked up and how many titles stayed unmatched.
    private const string MetadataRunName = "metadata.refresh";
    private static readonly Dictionary<string, DateTime> metadataFailures = [];
    private const string UnmatchedSentFile = "crash-reports-unmatched-sent";
    private static DateTime idleRunSent;

    // Metadata reports reach Sentry only while crash reports are on; off, the run summary is not even built.
    private static void HookMetadata(bool on)
    {
        MetadataReports.Starting = on ? () => enabled ? SentrySdk.StartTransaction(MetadataRunName, "metadata") : null : null;
        MetadataReports.Abandoned = on ? (trace, failed) => (trace as ITransactionTracer)?.Finish(failed ? SpanStatus.InternalError : SpanStatus.Cancelled) : null;
        MetadataReports.Failures = on ? MetadataFailed : null;
        MetadataReports.Runs = on ? MetadataRunEnded : null;
        // Only the window's: the hourly background check is a run of its own, and would send one an hour.
        TmdbRelay.Reports = on && process == "app" ? TmdbRelayed : null;
        HookPhoneLink(on);
    }

    // The first time in an app run that TMDB could be reached only through the room server: how many people's networks block
    // TMDB, and how, which the failure reports alone no longer show once the relay carries their lookups.
    private static void TmdbRelayed(TmdbRelayReport report)
    {
        if (!enabled) return;
        SentrySdk.CaptureMessage("TMDB reached through the room server's relay", scope =>
        {
            scope.Level = SentryLevel.Info;
            scope.SetTag("metadata.provider", "tmdb");
            scope.SetTag("metadata.network", report.Failure);
            scope.SetTag("metadata.dns", report.Dns);
            scope.SetFingerprint(["tmdb-relayed"]);
        });
    }

    // Phone links (PHONE-REMOTE.md, "Measuring the link"): one trace for each link's setup, from the phone's offer to its hello,
    // and one for each stretch of a paired link with its round trips and reads. Every one is sent (see TracesSampler): a PC
    // has a few links a day.
    private const string PhoneConnectName = "phone.connect", PhoneLinkName = "phone.link";
    private static readonly string[] PhoneConnectStages = ["ice", "channel", "hello"];
    private sealed class PhoneConnectTrace(ITransactionTracer transaction)
    {
        public readonly ITransactionTracer Transaction = transaction;
        public ISpan Stage = transaction.StartChild("phone.connect.stage", PhoneConnectStages[0]);
        public int Index;
    }
    private static void HookPhoneLink(bool on)
    {
        PhoneLinkReports.Connecting = on ? () => enabled ? new PhoneConnectTrace(SentrySdk.StartTransaction(PhoneConnectName, PhoneConnectName)) : null : null;
        PhoneLinkReports.ConnectStage = on ? PhoneConnectStage : null;
        PhoneLinkReports.Connects = on ? PhoneConnectEnded : null;
        PhoneLinkReports.WindowStarting = on ? () => enabled ? SentrySdk.StartTransaction(PhoneLinkName, PhoneLinkName) : null : null;
        PhoneLinkReports.Windows = on ? PhoneLinkWindowEnded : null;
    }
    // ICE connecting ends the "ice" stage and the data channel opening the "channel" one; the hello is the rest. Native threads
    // can tell them out of order, so a later stage ends every one before it.
    private static void PhoneConnectStage(object trace, string stage)
    {
        if (trace is not PhoneConnectTrace connect) return;
        var index = stage switch { "connected" => 1, "channel" => 2, _ => -1 };
        lock (connect)
        {
            if (index <= connect.Index) return;
            connect.Stage.Finish(SpanStatus.Ok);
            connect.Index = index;
            connect.Stage = connect.Transaction.StartChild("phone.connect.stage", PhoneConnectStages[index]);
        }
    }
    private static void PhoneConnectEnded(PhoneConnectReport report)
    {
        if (report.Trace is not PhoneConnectTrace connect || !enabled) return;
        var status = report.Outcome switch
        {
            "greeted" => SpanStatus.Ok,
            "failed" or "disconnected" => SpanStatus.Unavailable,
            "replaced" or "stopped" or "removed" => SpanStatus.Cancelled,
            "protocol" => SpanStatus.FailedPrecondition,
            "unreadable-offer" => SpanStatus.InvalidArgument,
            _ => SpanStatus.Aborted,
        };
        var transaction = connect.Transaction;
        transaction.SetTag("phone.outcome", report.Outcome);
        transaction.SetTag("phone.pairing", report.Pairing ? "yes" : "no");
        transaction.SetTag("phone.via", report.Via);
        transaction.SetTag("phone.path", report.Path);
        if (report.PhoneApp is { } app) transaction.SetTag("phone.app", app);
        transaction.SetData("candidates.local", report.Local);
        transaction.SetData("candidates.remote", report.Remote);
        lock (connect) connect.Stage.Finish(status);
        transaction.Finish(status);
    }
    private static void PhoneLinkWindowEnded(PhoneLinkWindow window)
    {
        if (window.Trace is not ITransactionTracer trace || !enabled) return;
        trace.SetTag("phone.path", window.Path);
        trace.SetTag("phone.via", window.Via);
        trace.SetTag("phone.end", window.End);
        if (window.PhoneApp is { } app) trace.SetTag("phone.app", app);
        foreach (var (name, value, unit) in window.Measurements)
            trace.SetMeasurement(name, value, unit switch { "ms" => MeasurementUnit.Duration.Millisecond, "byte" => MeasurementUnit.Information.Byte, _ => MeasurementUnit.None });
        trace.SetData("link.age_s", (long)window.LinkAge.TotalSeconds);
        trace.SetData("pongs", window.Pongs);
        trace.Finish(SpanStatus.Ok);
    }

    // One report per kind of failure an hour: a provider that is down fails every title, and one report says so.
    // A lookup that never reached its provider while Windows says this PC has no internet is not reported: it says nothing about
    // the provider, and each launch away from a network sent one for every provider and stage. The run's trace still counts it.
    // A provider whose name fails to resolve while the PC is online, such as one blocked on this network, is still reported.
    private static void MetadataFailed(MetadataFailure failure)
    {
        if (!enabled) return;
        var error = failure.Error;
        if (InternetConnection.Unreached(error) && !InternetConnection.Online()) return;
        var status = error is System.Net.Http.HttpRequestException { StatusCode: { } code } ? ((int)code).ToString() : null;
        var provider = failure.Provider ?? "unknown";
        string[] fingerprint = ["metadata-failure", failure.Stage, provider, error.GetType().FullName ?? "", status ?? ""];
        // The hour is reserved before capturing, so failures that arrive together send one report, and handed back when Sentry's
        // client did not take the report. A report it took is sent, or kept on disk until it can be, unless writing it failed.
        var key = string.Join("|", fingerprint);
        lock (metadataFailures)
        {
            if (metadataFailures.TryGetValue(key, out var at) && DateTime.UtcNow - at < TimeSpan.FromHours(1)) return;
            metadataFailures[key] = DateTime.UtcNow;
        }
        var id = SentrySdk.CaptureException(error, scope =>
        {
            scope.Level = SentryLevel.Warning;
            scope.SetTag("metadata.stage", failure.Stage);
            scope.SetTag("metadata.provider", provider);
            if (status is not null) scope.SetTag("http.status", status);
            // How the request failed to arrive, and for TMDB whether its relay was tried (TmdbRelay), which tell a blocked
            // provider from one that is down.
            if (InternetConnection.Unreached(error)) scope.SetTag("metadata.network", NetworkFailure.Describe(error));
            if (provider == "tmdb") scope.SetTag("metadata.relay", TmdbRelay.State.ToString().ToLowerInvariant());
            scope.SetFingerprint(fingerprint);
            if (FileNamesAllowed && failure.File is { } file) scope.SetExtra("file", file);
        });
        if (id == SentryId.Empty) lock (metadataFailures) metadataFailures.Remove(key);
    }

    private static void MetadataRunEnded(MetadataRun run)
    {
        if (!enabled) return;
        // A run that looked nothing up and nothing failed (most startup and folder-watcher runs) is sent once every six hours,
        // which keeps the library's counts current without a trace for each.
        var idle = run.LookedUp == 0 && run.ProviderFailures == 0 && run.ArtworkFailures == 0;
        if (idle && DateTime.UtcNow - idleRunSent < TimeSpan.FromHours(6)) return;
        if (idle) idleRunSent = DateTime.UtcNow;
        if (run.Trace is ITransactionTracer trace)
        {
            trace.SetTag("metadata.mode", run.Mode);
            trace.SetTag("metadata.providers", run.Providers);
            trace.SetTag("metadata.tmdb", run.TmdbAvailable ? "yes" : "no");
            foreach (var (name, value) in run.Measurements) trace.SetMeasurement(name, value);
            // Sentry keeps ten measurements at most, so the counts per reason go as span data.
            foreach (var (reason, count) in run.UnmatchedReasons) trace.SetData("unmatched." + Regex.Replace(reason.ToLowerInvariant(), "[^a-z0-9]+", "_"), count);
            trace.Finish(run.Completed ? SpanStatus.Ok : SpanStatus.Aborted);
        }
        // With file names allowed: the library's unmatched titles, after a run that looked something up, when the list changed.
        if (!FileNamesAllowed || run.LookedUp == 0 || run.LibraryUnmatched.Count == 0) return;
        var list = string.Join("\n", run.LibraryUnmatched.Select(x => $"{x.Reason}\t{x.Files}\t{x.File}"));
        // The same list is sent once, also across launches; only a hash of it is kept beside the library.
        var sentPath = Path.Combine(Data, UnmatchedSentFile);
        var hash = Convert.ToHexString(System.Security.Cryptography.SHA256.HashData(System.Text.Encoding.UTF8.GetBytes(list)));
        try { if (File.Exists(sentPath) && File.ReadAllText(sentPath).Trim() == hash) return; }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
        var text = $"{run.LibraryUnmatched.Count} of {run.LibraryTitles} titles unmatched\nreason\tfiles\tfirst file\n{list}\n";
        var id = SentrySdk.CaptureMessage("Unmatched files in the library", scope =>
        {
            scope.SetFingerprint(["metadata-unmatched-files"]);
            scope.SetTag("metadata.library_unmatched", run.LibraryUnmatched.Count.ToString());
            scope.SetExtra("unmatched", string.Join("\n", run.LibraryUnmatched.Take(100).Select(x => $"{x.Reason}  {x.File}")));
            scope.AddAttachment(System.Text.Encoding.UTF8.GetBytes(text), "unmatched-files.txt", AttachmentType.Default, "text/plain");
        }, SentryLevel.Info);
        // Marked as sent only once Sentry's client took the list (see MetadataFailed).
        if (id == SentryId.Empty) return;
        try { File.WriteAllText(sentPath, hash); }
        catch (Exception ex) when (ex is IOException or UnauthorizedAccessException) { }
    }
}
