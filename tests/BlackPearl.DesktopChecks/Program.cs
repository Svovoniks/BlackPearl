using System.Reflection;
using System.IO;
using System.Diagnostics;
using System.Collections.ObjectModel;
using System.Windows;
using System.Windows.Threading;
using BlackPearl.Core;
using BlackPearl.Desktop;

static class Program
{
    [STAThread]
    static void Main(string[] args)
    {
        if (args.FirstOrDefault() == "--copy-library") { Environment.ExitCode = ScratchLibrary.Run(args[1], args[2]); return; }
        if (args.FirstOrDefault() == "--scratch-library")
        {
            var scratchChecks = 0;
            ScratchLibraryChecks.Run((condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); scratchChecks++; });
            Console.WriteLine($"{scratchChecks} scratch library checks passed."); return;
        }
        if (HiddenDesktop.Relaunch(out var hiddenExitCode)) { Environment.ExitCode = hiddenExitCode; return; }
        // Voice runs on simulated devices so the checks never open the microphone; --voice-devices checks the real ones,
        // and --voice-live watches the processing on a chosen one.
        if (args.FirstOrDefault() is not ("--voice-devices" or "--voice-live" or "--voice-echo")) Environment.SetEnvironmentVariable("BLACKPEARL_SIMULATED_AUDIO", "1");
        // Settings > Plugins checks an empty local catalog, so opening the tab never reaches GitHub.
        var emptyCatalog = Path.Combine(Path.GetTempPath(), "blackpearl-empty-catalog"); Directory.CreateDirectory(emptyCatalog);
        Environment.SetEnvironmentVariable("BLACKPEARL_PLUGIN_CATALOG", emptyCatalog);
        // Auto-download never registers a task, link or notification identity with Windows during the checks; the probe does, on its own scratch library.
        // Its desktop icon goes to a scratch folder, never the real desktop.
        var desktop = Path.Combine(Path.GetTempPath(), "blackpearl-check-desktop-" + Guid.NewGuid().ToString("N")[..8]); Directory.CreateDirectory(desktop);
        Environment.SetEnvironmentVariable("BLACKPEARL_DESKTOP", desktop);
        if (args.FirstOrDefault() == "--follow-system-probe") { FollowSystemProbe.Run(args[1]); return; }
        if (args.FirstOrDefault() == "--crash-report-cache")
        {
            var cacheChecks = 0;
            CrashReportCacheChecks.Run((condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); cacheChecks++; });
            Console.WriteLine($"{cacheChecks} crash report cache checks passed."); return;
        }
        Environment.SetEnvironmentVariable("BLACKPEARL_FOLLOW_SYSTEM", "off");
        if (args.FirstOrDefault() == "--background-relay")
        {
            // The background episode check's TMDB relay set-up on its own, on the library BLACKPEARL_DATA names. It changes that
            // library's settings for a moment, so it never runs on the usual one.
            if (string.IsNullOrWhiteSpace(Environment.GetEnvironmentVariable("BLACKPEARL_DATA")))
                throw new InvalidOperationException("Set BLACKPEARL_DATA to a scratch library (scripts/scratch-library.ps1) or an empty folder first.");
            var relayChecks = 0;
            FollowingChecks.BackgroundRelay(new LibraryStore(BlackPearl.Desktop.Program.DataDirectory, deferRetention: true), (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); relayChecks++; });
            Console.WriteLine($"{relayChecks} background relay checks passed."); return;
        }
        // A window closed here never starts the phone host or changes Windows' sign-in entry, even on a scratch copy of a
        // library with the phone remote on, whose phones would otherwise reach the copy.
        Environment.SetEnvironmentVariable("BLACKPEARL_PHONE_HOST", "off");
        // The phone remote's home-network listener stays on this PC: listening on the network would raise Windows Firewall's prompt.
        Environment.SetEnvironmentVariable("BLACKPEARL_PHONE_LAN", "loopback");
        if (args.FirstOrDefault() == "--video-frames")
        {
            VideoFrameChecks.Run(Path.GetFullPath(args.ElementAtOrDefault(1) ?? Path.Combine("artifacts", "video-frames-" + Guid.NewGuid().ToString("N")))).GetAwaiter().GetResult(); return;
        }
        if (args.FirstOrDefault() == "--language-probe") { LanguageProbe.Run(args.Skip(1)).GetAwaiter().GetResult(); return; }
        if (args.FirstOrDefault() == "--metadata-probe") { MetadataProbe.Run(args[1], args[2]).GetAwaiter().GetResult(); return; }
        if (args.FirstOrDefault() == "--remaining-audit") { MetadataProbe.Audit(args[1], args[2], args.Contains("--apply")).GetAwaiter().GetResult(); return; }
        if (args.FirstOrDefault() == "--render-screens")
        {
            // Uses the library in BLACKPEARL_DATA; point it at a copy, never at a live profile.
            if (Environment.GetEnvironmentVariable("BLACKPEARL_DATA") is null) throw new InvalidOperationException("Set BLACKPEARL_DATA to a library copy.");
            Environment.SetEnvironmentVariable("BLACKPEARL_DISABLE_UPDATES", "1");
            System.Windows.Media.RenderOptions.ProcessRenderMode = System.Windows.Interop.RenderMode.SoftwareOnly; // deterministic captures; App.OnStartup uses this only as a fallback
            new LibraryStore(Environment.GetEnvironmentVariable("BLACKPEARL_DATA")!).Setting("artwork", "false");
            var renderApp = new Application { ShutdownMode = ShutdownMode.OnExplicitShutdown, Resources = LoadAppResources() };
            SynchronizationContext.SetSynchronizationContext(new DispatcherSynchronizationContext(Dispatcher.CurrentDispatcher));
            var renderWindow = new MainWindow { Left = -20000, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
            // --scale draws as a display at that scaling would (1.5 is the user's); without it, the window's own display.
            var scaleAt = Array.IndexOf(args, "--scale");
            var size = args.Skip(2).Where((value, i) => value != "--settings" && (scaleAt < 0 || (i + 2 != scaleAt && i + 2 != scaleAt + 1))).ToArray();
            renderWindow.Loaded += async (_, _) =>
            {
                // Set once the window exists: before that, creating its window takes the display's scaling instead.
                if (scaleAt > 0) Rescale(renderWindow, double.Parse(args[scaleAt + 1], System.Globalization.CultureInfo.InvariantCulture));
                try { await ScreenRender.Run(renderWindow, args[1], size.Length > 1 ? int.Parse(size[0]) : 1280, size.Length > 1 ? int.Parse(size[1]) : 810, args.Contains("--settings")); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { renderWindow.Close(); renderApp.Shutdown(); }
            };
            renderWindow.Show(); renderApp.Run(); return;
        }
        var directory = Path.GetFullPath(Path.Combine("artifacts/library-responsiveness-check", Guid.NewGuid().ToString("N"))); Directory.CreateDirectory(directory);
        Environment.SetEnvironmentVariable("BLACKPEARL_DATA", directory);
        Environment.SetEnvironmentVariable("BLACKPEARL_DISABLE_UPDATES", "1");
        var store = new LibraryStore(directory); store.Setting("artwork", "false");
        store.Setting("folders", Wire.Serialize(new[] { new LibraryFolder(directory) }));
        var entries = Enumerable.Range(0, 750).Select(index => new MediaItem("item-" + index, Path.Combine(directory, "movie-" + index + ".mp4"), $"Movie {index:0000}", "Movie", ProviderIds: new() { ["imdb"] = "tt" + index })).ToArray();
        foreach (var entry in entries) store.Save(entry);
        var startupQueue = new SavedQueue("startup-queue", "Startup queue", [entries[0].Id, entries[^1].Id]);
        store.Setting("queues", Wire.Serialize(new[] { startupQueue })); store.Setting("activeQueue", startupQueue.Id);
        store.Setting("queue", Wire.Serialize(startupQueue.MediaIds)); store.Setting("queuePosition", "1");
        store.Setting("watched:" + entries[3].Id, "true");
        var app = new Application();
        SynchronizationContext.SetSynchronizationContext(new DispatcherSynchronizationContext(Dispatcher.CurrentDispatcher));
        app.Resources = LoadAppResources();
        if (args.FirstOrDefault() == "--metadata-picker")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            app.Dispatcher.BeginInvoke(async () =>
            {
                try { await MetadataPickerChecks.Run(directory); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { app.Shutdown(); }
            });
            app.Run(); return;
        }
        if (args.FirstOrDefault() == "--acquisition-layout")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            var layoutWindow = new MainWindow { Left = 0, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
            layoutWindow.Loaded += (_, _) =>
            {
                var count = 0;
                try { AcquisitionLayoutChecks.Run(layoutWindow, directory, (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} acquisition layout checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { layoutWindow.Close(); app.Shutdown(); }
            };
            layoutWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() == "--subtitle-search")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            var subtitleWindow = new MainWindow { Left = 0, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
            subtitleWindow.Loaded += async (_, _) =>
            {
                var count = 0;
                try { await SubtitleSearchChecks.Run(subtitleWindow, directory, (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} subtitle search checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { subtitleWindow.Close(); app.Shutdown(); }
            };
            subtitleWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() == "--voice-ui")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            var voiceWindow = new MainWindow { Left = -20000, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
            voiceWindow.Loaded += async (_, _) =>
            {
                var count = 0;
                try { await VoiceUiChecks.Run(voiceWindow, store, directory, (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} voice UI checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { voiceWindow.Close(); app.Shutdown(); }
            };
            voiceWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() == "--hostless-rooms")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            var roomWindow = new MainWindow { Left = -20000, Top = 0, Width = 1280, Height = 820, WindowStartupLocation = WindowStartupLocation.Manual };
            roomWindow.Loaded += async (_, _) =>
            {
                var count = 0;
                // --scale draws the screenshots as a display at that scaling would.
                if (Array.IndexOf(args, "--scale") is > 0 and var scaleAt) Rescale(roomWindow, double.Parse(args[scaleAt + 1], System.Globalization.CultureInfo.InvariantCulture));
                try { await HostlessRoomUiChecks.Run(roomWindow, store, directory, (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} hostless room UI checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { roomWindow.Close(); app.Shutdown(); }
            };
            roomWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() == "--library-picker")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            // On screen, so the picker's menu opens where it would for the user and its window can be measured.
            var pickerWindow = new MainWindow { Left = 0, Top = 0, Width = 1280, Height = 820, WindowStartupLocation = WindowStartupLocation.Manual };
            pickerWindow.Loaded += async (_, _) =>
            {
                var count = 0;
                if (Array.IndexOf(args, "--scale") is > 0 and var scaleAt) Rescale(pickerWindow, double.Parse(args[scaleAt + 1], System.Globalization.CultureInfo.InvariantCulture));
                try { await LibraryPickerChecks.Run(pickerWindow, store, directory, (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} library picker checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { pickerWindow.Close(); app.Shutdown(); }
            };
            pickerWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() == "--stream-quality")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            // --width makes the window as narrow as a small screen keeps it: the build runners' 1024-wide screen held it to about 1044.
            var qualityWindow = new MainWindow { Left = -20000, Top = 0, Width = Array.IndexOf(args, "--width") is > 0 and var widthAt ? double.Parse(args[widthAt + 1], System.Globalization.CultureInfo.InvariantCulture) : 1280, Height = 820, WindowStartupLocation = WindowStartupLocation.Manual };
            qualityWindow.Loaded += async (_, _) =>
            {
                var count = 0;
                // --scale draws the screenshots as a display at that scaling would.
                if (Array.IndexOf(args, "--scale") is > 0 and var scaleAt) Rescale(qualityWindow, double.Parse(args[scaleAt + 1], System.Globalization.CultureInfo.InvariantCulture));
                try { await StreamQualityChecks.Run(qualityWindow, store, directory, (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} stream quality UI checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { qualityWindow.Close(); app.Shutdown(); }
            };
            qualityWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() is "--player-close" or "--player-close-pip" or "--player-close-fullscreen")
        {
            // Closes its window as the check, so each way of closing runs in a process of its own.
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            var closeWindow = new MainWindow { Left = -20000, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
            closeWindow.Loaded += async (_, _) =>
            {
                var count = 0;
                try { await PlayerCloseChecks.Run(closeWindow, directory, args[0] switch { "--player-close-pip" => "picture in picture", "--player-close-fullscreen" => "fullscreen", _ => "the full player" }, (condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} player close checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { if (closeWindow.IsLoaded) closeWindow.Close(); app.Shutdown(); }
            };
            closeWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() == "--shuffle")
        {
            // Shuffle on its own, without the whole suite.
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            var shuffleWindow = new MainWindow { Left = -20000, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
            shuffleWindow.Loaded += async (_, _) =>
            {
                var count = 0;
                void Pass(bool condition, string name) { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }
                try { await ShuffleChecks.Run(shuffleWindow, Pass); Console.WriteLine($"{count} shuffle checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { if (shuffleWindow.IsLoaded) shuffleWindow.Close(); app.Shutdown(); }
            };
            shuffleWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() == "--phone-lan")
        {
            // The home network's firewall verdicts and Settings lines, without the whole suite.
            var count = 0;
            try { PhoneLanChecks.Run((condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} phone home-network checks passed."); }
            catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
            return;
        }
        if (args.FirstOrDefault() == "--phone-takeover")
        {
            // A phone taking over the video playing here, without the whole suite.
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            var takeOverWindow = new MainWindow { Left = -20000, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
            takeOverWindow.Loaded += async (_, _) =>
            {
                var count = 0;
                void Pass(bool condition, string name) { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }
                try { await PhoneTakeOverChecks.Run(takeOverWindow, Pass); Console.WriteLine($"{count} phone takeover checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { if (takeOverWindow.IsLoaded) takeOverWindow.Close(); app.Shutdown(); }
            };
            takeOverWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() == "--guest-recovery")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            var recoveryWindow = new MainWindow { Left = -20000, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
            recoveryWindow.Loaded += async (_, _) =>
            {
                try { await GuestRecoveryChecks.Run(recoveryWindow, directory); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { recoveryWindow.Close(); app.Shutdown(); }
            };
            recoveryWindow.Show(); app.Run(); return;
        }
        if (args.FirstOrDefault() == "--ui-findings")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            UiFindingsChecks.Run(); app.Shutdown(); return;
        }
        if (args.FirstOrDefault() == "--ui-experience")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            UiExperienceChecks.Run(); app.Shutdown(); return;
        }
        if (args.FirstOrDefault() == "--player-layout")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            PlayerLayoutChecks.Run(); app.Shutdown(); return;
        }
        if (args.FirstOrDefault() == "--room-playback-status")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            RoomPlaybackStatusChecks.Run(args.Contains("--screenshots")); app.Shutdown(); return;
        }
        if (args.FirstOrDefault() == "--phone-library")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            app.Dispatcher.BeginInvoke(async () =>
            {
                try { await PhoneLibraryChecks.Run(directory); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { app.Shutdown(); }
            });
            app.Run(); return;
        }
        if (args.FirstOrDefault() == "--phone-titles")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            app.Dispatcher.BeginInvoke(async () =>
            {
                try { await PhoneTitlesChecks.Run(directory); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { app.Shutdown(); }
            });
            app.Run(); return;
        }
        if (args.FirstOrDefault() == "--room-tracks")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            app.Dispatcher.BeginInvoke(async () =>
            {
                try { await RoomTrackChecks.Run(args[1], directory); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { app.Shutdown(); }
            });
            app.Run(); return;
        }
        if (args.FirstOrDefault() == "--session-tracks")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            app.Dispatcher.BeginInvoke(async () =>
            {
                try { await SessionTrackChecks.Run(directory); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { app.Shutdown(); }
            });
            app.Run(); return;
        }
        if (args.FirstOrDefault() == "--language-detection")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            app.Dispatcher.BeginInvoke(async () =>
            {
                try { await LanguageDetectionChecks.Run(directory); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { app.Shutdown(); }
            });
            app.Run(); return;
        }
        if (args.FirstOrDefault() == "--track-preferences")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            TrackPreferenceChecks.Run(args[1]); app.Shutdown(); return;
        }
        if (args.FirstOrDefault() == "--guest-library-layout")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            GuestLibraryLayoutChecks.Run(); app.Shutdown(); return;
        }
        if (args.FirstOrDefault() == "--host-library-browse")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            HostLibraryBrowseChecks.Run(directory); app.Shutdown(); return;
        }
        if (args.FirstOrDefault() == "--voice-devices")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            app.Dispatcher.BeginInvoke(async () =>
            {
                var count = 0;
                try { await VoiceDeviceChecks.Run((condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} voice device checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { app.Shutdown(); }
            });
            app.Run(); return;
        }
        if (args.FirstOrDefault() == "--voice-probe") { VoiceProbe.Run(args[1], args.ElementAtOrDefault(2)); return; }
        if (args.FirstOrDefault() == "--voice-render") { VoiceProbe.Render(args[1], args[2], args.ElementAtOrDefault(3)); return; }
        if (args.FirstOrDefault() == "--voice-echo") { Task.Run(() => VoiceProbe.Echo(args[1], args[2], args[3], args[4], args.ElementAtOrDefault(5))).GetAwaiter().GetResult(); return; }
        if (args.FirstOrDefault() == "--voice-compare") { VoiceProbe.Compare(args[1], args.ElementAtOrDefault(2)); return; }
        if (args.FirstOrDefault() == "--voice-live") { Task.Run(() => VoiceProbe.Live(args[1], int.Parse(args[2]), args.ElementAtOrDefault(3), args.ElementAtOrDefault(4), args.ElementAtOrDefault(5))).GetAwaiter().GetResult(); return; }
        if (args.FirstOrDefault() == "--voice-processing")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            app.Dispatcher.BeginInvoke(async () =>
            {
                var count = 0;
                try { await VoiceProcessingChecks.Run((condition, name) => { if (!condition) throw new Exception("FAIL: " + name); Console.WriteLine("PASS: " + name); count++; }); Console.WriteLine($"{count} voice processing checks passed."); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { app.Shutdown(); }
            });
            app.Run(); return;
        }
        if (args.FirstOrDefault() == "--home")
        {
            app.ShutdownMode = ShutdownMode.OnExplicitShutdown;
            app.Dispatcher.BeginInvoke(async () =>
            {
                try { await HomeChecks.Run(directory); }
                catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
                finally { app.Shutdown(); }
            });
            app.Run(); return;
        }
        // On the hidden desktop nothing composes the screen, and hardware rendering leaves the dispatcher idle for about 90 ms
        // after the first frame, waiting for it to be presented: input timers don't run until it is. On a user's desktop that
        // wait doesn't happen, so it would make the startup gate measure the test desktop rather than the app. Software
        // rendering presents at once there, and the gate sees the same pauses as on a visible desktop.
        if (HiddenDesktop.Active) System.Windows.Media.RenderOptions.ProcessRenderMode = System.Windows.Interop.RenderMode.SoftwareOnly;
        var startupGaps = new List<double>(); var startupClock = Stopwatch.StartNew(); var startupPrior = startupClock.Elapsed.TotalMilliseconds;
        var startupHeartbeat = new DispatcherTimer(DispatcherPriority.Input) { Interval = TimeSpan.FromMilliseconds(10) };
        startupHeartbeat.Tick += (_, _) => { var now = startupClock.Elapsed.TotalMilliseconds; startupGaps.Add(now - startupPrior); startupPrior = now; };
        var window = new MainWindow { Left = -20000, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
        var checks = 0;
        void Check(bool condition, string message) { if (!condition) throw new Exception("FAIL: " + message); checks++; Console.WriteLine("PASS: " + message); }
        try
        {
            Check(MetadataCredential.Load(directory) == "", "new profile has no saved token");
            MetadataCredential.Save(directory, "fixture-token-one");
            Check(MetadataCredential.Load(directory) == "fixture-token-one", "credential vault restores a saved token");
            MetadataCredential.Save(directory, "fixture-token-two");
            Check(MetadataCredential.Load(directory) == "fixture-token-two", "credential vault replaces a saved token");
            MetadataCredential.Save(directory, "");
            Check(MetadataCredential.Load(directory) == "", "clearing the token removes the saved credential");
        }
        finally { MetadataCredential.Save(directory, ""); }
        window.Loaded += async (_, _) =>
        {
            try
            {
                startupPrior = startupClock.Elapsed.TotalMilliseconds; startupHeartbeat.Start();
                typeof(MainWindow).GetMethod("ShowPage", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, ["Library"]);
                await Task.Delay(2500);
                await CheckScrolling(Check);
                var field = typeof(MainWindow).GetField("libraryCards", BindingFlags.NonPublic | BindingFlags.Instance)!;
                var cards = (ObservableCollection<LibraryCardView>)field.GetValue(window)!;
                Check(cards.Count == entries.Length, "large library is displayed");
                Check(cards.Single(card => card.Card.Media.Id == entries[3].Id).IsWatched, "background startup restores persisted watched flags");
                var restoredQueue = (List<MediaItem>)typeof(MainWindow).GetField("queue", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!;
                Check(restoredQueue.Select(item => item.Id).SequenceEqual(startupQueue.MediaIds) && store.Setting("queuePosition") == "1",
                    "background startup restores queue order and cursor before persisting them");
                startupHeartbeat.Stop();
                Console.WriteLine($"Startup max input gap: {startupGaps.DefaultIfEmpty().Max():F1} ms");
                Check(startupGaps.Count > 20 && startupGaps.Max() < 350, "startup library loading keeps processing input");
                var grid = (System.Windows.Controls.ItemsControl)window.FindName("PosterGrid");
                int Realized() => Enumerable.Range(0, cards.Count).Count(index => grid.ItemContainerGenerator.ContainerFromIndex(index) is not null);
                Check(Realized() < 50, "large library realizes only visible rows");
                var libraryScroll = (System.Windows.Controls.ScrollViewer)window.FindName("LibraryScroll");
                libraryScroll.ScrollToBottom(); await Task.Delay(150);
                Console.WriteLine($"Library viewport {libraryScroll.ViewportHeight:F0}, extent {libraryScroll.ExtentHeight:F0}, offset {libraryScroll.VerticalOffset:F0}, realized {Realized()}");
                Check(grid.ItemContainerGenerator.ContainerFromIndex(cards.Count - 1) is not null && Realized() < 50,
                    "scrolling reaches the final card without realizing the entire library");
                libraryScroll.ScrollToTop(); await Task.Delay(150);
                var originalWidth = window.Width; window.Width = 900; await Task.Delay(150);
                libraryScroll.ScrollToBottom(); await Task.Delay(150);
                Check(grid.ItemContainerGenerator.ContainerFromIndex(cards.Count - 1) is not null && Realized() < 50,
                    "resizing recalculates library rows and keeps the final card reachable");
                window.Width = originalWidth; libraryScroll.ScrollToTop(); await Task.Delay(150);
                await LibraryScrollingChecks.Run(grid, libraryScroll, Check);
                // A click focuses a card; focusing a half-visible card must not scroll the grid.
                libraryScroll.ScrollToVerticalOffset(165); await Task.Delay(150);
                var halfVisible = Enumerable.Range(0, grid.Items.Count).Select(index => grid.ItemContainerGenerator.ContainerFromIndex(index) as FrameworkElement)
                    .Where(container => container is not null).Select(container =>
                    {
                        var top = container!.TransformToAncestor(libraryScroll).Transform(new Point()).Y;
                        return (container, top);
                    }).First(pair => pair.top < libraryScroll.ViewportHeight && pair.top + 312 > libraryScroll.ViewportHeight).container;
                var requests = new List<string>();
                void Trace(object sender, RequestBringIntoViewEventArgs e) => requests.Add(e.TargetObject?.GetType().Name + (e.Handled ? " handled" : ""));
                window.AddHandler(FrameworkElement.RequestBringIntoViewEvent, (RequestBringIntoViewEventHandler)Trace, true);
                var cardButton = LibraryScrollingChecks.Descendants(halfVisible).OfType<System.Windows.Controls.Button>().First(button => button.Tag is LibraryCard);
                var before = libraryScroll.VerticalOffset;
                cardButton.Focus(); await Task.Delay(150);
                window.RemoveHandler(FrameworkElement.RequestBringIntoViewEvent, (RequestBringIntoViewEventHandler)Trace);
                Console.WriteLine($"Focus requests: {string.Join(", ", requests)}; offset {before} -> {libraryScroll.VerticalOffset}");
                Check(Math.Abs(libraryScroll.VerticalOffset - before) < .5, "focusing a half-visible library card does not scroll the grid");
                var tick = LibraryScrollingChecks.Descendants(halfVisible).OfType<System.Windows.Controls.Button>().First(button => button.Tag is not LibraryCard);
                tick.Focus(); await Task.Delay(150);
                Check(Math.Abs(libraryScroll.VerticalOffset - before) < .5, "focusing the watched tick on a half-visible card does not scroll the grid");
                System.Windows.Input.Keyboard.ClearFocus(); libraryScroll.ScrollToTop(); await Task.Delay(150);
                var previous = cards.ToArray();
                await CheckSearchLayout(window, Check);
                var tracker = new LibraryCardView(new("Example", "Movie", null, entries[0], "movie"));
                var properties = new List<string>(); tracker.PropertyChanged += (_, e) => properties.Add(e.PropertyName!);
                tracker.Update(tracker.Card with { Media = entries[0] with { Overview = "New metadata" } });
                Check(properties.SequenceEqual(["Card"]), "metadata-only update keeps poster and displayed text bindings intact");
                var posterPath = Path.Combine(directory, "thumbnail.png");
                await File.WriteAllBytesAsync(posterPath, Convert.FromBase64String("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aXioAAAAASUVORK5CYII="));
                tracker.Update(tracker.Card with { Poster = posterPath });
                await tracker.LoadPosterAsync();
                Check(tracker.Poster?.IsFrozen == true, "background thumbnail decode returns a frozen WPF image");
                var frozen = tracker.Poster; await tracker.LoadPosterAsync();
                Check(ReferenceEquals(frozen, tracker.Poster), "unchanged image is reused");
                var dead = new LibraryCardView(tracker.Card with { Poster = Path.Combine(directory, "missing.png") });
                await dead.LoadPosterAsync(); await dead.LoadPosterAsync();
                Check(dead.Poster is null, "missing poster keeps fallback without reloading forever");
                await File.WriteAllBytesAsync(dead.Card.Poster!, await File.ReadAllBytesAsync(posterPath));
                dead.Update(dead.Card); await dead.LoadPosterAsync();
                Check(dead.Poster?.IsFrozen == true, "poster created at the same path retries after an earlier load failure");
                File.SetLastWriteTimeUtc(posterPath, File.GetLastWriteTimeUtc(posterPath).AddSeconds(2));
                tracker.Update(tracker.Card); await tracker.LoadPosterAsync();
                Check(tracker.Poster is not null && !ReferenceEquals(frozen, tracker.Poster), "replaced image at the same path invalidates the WPF thumbnail cache");
                var retained = tracker.Poster;
                var replacementPath = Path.Combine(directory, "replacement.png");
                await File.WriteAllBytesAsync(replacementPath, await File.ReadAllBytesAsync(posterPath));
                var blankFrames = 0;
                tracker.PropertyChanged += (_, e) => { if (e.PropertyName == "Poster" && tracker.Poster is null) blankFrames++; };
                tracker.Update(tracker.Card with { Poster = replacementPath });
                Check(ReferenceEquals(retained, tracker.Poster), "artwork refresh retains old image while replacement decodes");
                await tracker.LoadPosterAsync();
                Check(blankFrames == 0 && tracker.Poster is not null, "successful artwork replacement never publishes a blank frame");
                retained = tracker.Poster;
                tracker.Update(tracker.Card with { Poster = Path.Combine(directory, "failed-replacement.png") }); await tracker.LoadPosterAsync();
                Check(ReferenceEquals(retained, tracker.Poster), "failed artwork replacement keeps the previous image");
                await PosterLeaseChecks.Run(directory, entries[0], Check);
                var episodeView = new LibraryCardView(new("Episode 1", "Example", posterPath, entries[0] with { Series = "Example", Season = 1, Episode = 1, RuntimeMinutes = 20 }, "episode"));
                episodeView.SetPlayback(600000, false);
                Check(episodeView.Progress == 50 && episodeView.PlaybackLabel == "Resume · 10:00", "episode playback progress uses runtime and saved resume point");
                episodeView.SetPlayback(0, true);
                Check(episodeView.Progress == 100 && episodeView.PlaybackLabel == "Watched", "completed episode retains watched progress");
                Check(episodeView.IsWatched, "completed episodes expose the watched checkmark state");
                episodeView.SetPlayback(0, false);
                Check(!episodeView.IsWatched, "restarting an episode clears its watched checkmark state");
                var movieView = new LibraryCardView(new("Movie", "", null, entries[0], "movie"));
                movieView.SetPlayback(0, true);
                Check(movieView.IsWatched, "watched checkmark state is available for movies as well as episodes");
                var episodeButton = new System.Windows.Controls.Button { Style = (Style)app.Resources["PosterCard"], DataContext = episodeView };
                episodeButton.Measure(new Size(600, 600)); await Dispatcher.Yield(DispatcherPriority.DataBind);
                Check(episodeButton.Width == 300 && episodeButton.Height == 278, "episode cards use landscape layout without changing movie cards");

                var gaps = new List<double>(); var clock = Stopwatch.StartNew(); var prior = clock.Elapsed.TotalMilliseconds;
                var heartbeat = new DispatcherTimer(DispatcherPriority.Input) { Interval = TimeSpan.FromMilliseconds(10) };
                heartbeat.Tick += (_, _) => { var now = clock.Elapsed.TotalMilliseconds; gaps.Add(now - prior); prior = now; };
                heartbeat.Start();
                var activeStore = (LibraryStore)typeof(MainWindow).GetField("library", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!;
                await Task.Run(() => { foreach (var entry in entries) activeStore.Save(entry with { Overview = "Updated during scan" }); });
                await Task.Delay(1500); heartbeat.Stop();
                Check(cards.Count == previous.Length && cards.Zip(previous).All(pair => ReferenceEquals(pair.First, pair.Second)),
                    "scan updates preserve all existing card instances");
                Check(cards.All(card => card.Card.Media.Overview == "Updated during scan"), "incremental metadata reaches every card");
                Check(grid.IsEnabled, "background refresh leaves the library interactive");
                typeof(MainWindow).GetMethod("FilterLibrary", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, [false, false]);
                Check(grid.IsEnabled, "full refresh never dims or disables the poster grid");
                Console.WriteLine($"Observed {gaps.Count} input heartbeats; maximum gap {(gaps.Count == 0 ? 0 : gaps.Max()):F1} ms.");
                Check(gaps.Count > 50 && gaps.Max() < 250, "dispatcher input continues during 750 scan updates");
                await CheckLibraryNavigation(window, activeStore, cards, directory, posterPath, Check);
                CheckRoomSettings(window, activeStore, Check);
                CheckQueueEditing(window, activeStore, Check);
                PreferenceNavigationChecks.Run(window, activeStore, Check);
                await QueuePlaybackChecks.Run(window, activeStore, directory, Check);
                await EpisodeEndChecks.Run(window, Check);
                await MusicPlaybackChecks.Run(window, Check);
                await LoopChecks.Run(window, Check);
                await ShuffleChecks.Run(window, Check);
                await OpenFileChecks.Run(window, Check);
                RenameChecks.Run(Check);
                await PictureInPictureChecks.Run(window, Check);
                await EndedSeekChecks.Run(window, Check);
                await PhoneTakeOverChecks.Run(window, Check);
                PhoneLanChecks.Run(Check);
                await LocalAviAudioChecks.Run(window, Check);
                await CheckBackNavigation(window, Check);
                PlayerInteractionChecks.Run(window, Check);
                UnavailableLibraryChecks.Run(window, activeStore, directory, Check);
                UnmatchedLibraryChecks.Run(window, activeStore, directory, Check);
                CardSelectionChecks.Run(window, activeStore, directory, Check);
                FilmVersionChecks.Run(window, activeStore, directory, Check);
                WantedLibraryChecks.Run(window, activeStore, directory, Check);
                AcquisitionChecks.Run(window, activeStore, directory, Check);
                FollowingChecks.Run(window, activeStore, directory, Check);
                await PlayerShutdownChecks.Run(window, Check);
                await RoomRecoveryChecks.Run(window, directory, Check);
                await GuestRecoveryChecks.Run(window, directory, Check);
                await VoiceUiChecks.Run(window, activeStore, directory, Check);
                Console.WriteLine($"Input heartbeat: maximum {gaps.Max():F1} ms; p95 {gaps.Order().ElementAt((int)(gaps.Count * .95)):F1} ms");
                Console.WriteLine($"{checks} desktop responsiveness checks passed.");
            }
            catch (Exception ex) { Console.Error.WriteLine(ex); Environment.ExitCode = 1; }
            finally { window.Close(); app.Shutdown(); }
        };
        app.Run(window);
    }

    // App.xaml's resources without its compiled code-behind, so checks run against the same styles as the app.
    private static ResourceDictionary LoadAppResources()
    {
        var resourceXml = System.Xml.Linq.XDocument.Load("src/BlackPearl.Desktop/App.xaml");
        var resourceRoot = new System.Xml.Linq.XElement(System.Xml.Linq.XName.Get("ResourceDictionary", "http://schemas.microsoft.com/winfx/2006/xaml/presentation"), resourceXml.Root!.Elements().Single().Elements());
        resourceRoot.SetAttributeValue(System.Xml.Linq.XNamespace.Xmlns + "x", "http://schemas.microsoft.com/winfx/2006/xaml");
        resourceRoot.SetAttributeValue(System.Xml.Linq.XNamespace.Xmlns + "local", "clr-namespace:BlackPearl.Desktop;assembly=BlackPearl");
        foreach (var element in resourceRoot.Descendants().Where(element => element.Name.NamespaceName == "clr-namespace:BlackPearl.Desktop"))
            element.Name = System.Xml.Linq.XName.Get(element.Name.LocalName, "clr-namespace:BlackPearl.Desktop;assembly=BlackPearl");
        // Attached properties set in a template, such as local:RoundedClip.Radius, need the assembly as well.
        foreach (var attribute in resourceRoot.Descendants().SelectMany(element => element.Attributes()).Where(attribute => attribute.Name.NamespaceName == "clr-namespace:BlackPearl.Desktop").ToArray())
        {
            attribute.Parent!.SetAttributeValue(System.Xml.Linq.XName.Get(attribute.Name.LocalName, "clr-namespace:BlackPearl.Desktop;assembly=BlackPearl"), attribute.Value);
            attribute.Remove();
        }
        return (ResourceDictionary)System.Windows.Markup.XamlReader.Parse(resourceRoot.ToString());
    }
    private static async Task CheckLibraryNavigation(MainWindow window, LibraryStore store, ObservableCollection<LibraryCardView> cards,
        string directory, string poster, Action<bool, string> check)
    {
        var show = new MediaItem("navigation-show", Path.Combine(directory, "Show S01E01.mkv"), "Navigation Show", "Show", Series: "Navigation Show", Season: 1, Episode: 1, EpisodeTitle: "The Beginning", ProviderIds: new() { ["imdb"] = "tt-navigation-show" });
        var special = show with { Id = "navigation-special", Path = Path.Combine(directory, "Show S00E01.mkv"), Season = 0 };
        var unknown = show with { Id = "navigation-unknown", Path = Path.Combine(directory, "Unknown episode.mkv"), Season = null };
        var anime = show with { Id = "navigation-anime", Path = Path.Combine(directory, "Anime S01E01.mkv"), Kind = "Anime", Series = "Navigation Anime", Title = "Navigation Anime", ProviderIds = new() { ["imdb"] = "tt-navigation-anime" } };
        var animeMovie = new MediaItem("navigation-anime-film", Path.Combine(directory, "Anime film.mkv"), "Navigation Anime Film", "Anime", Poster: poster, Available: false);
        foreach (var item in new[] { show, special, unknown, anime, animeMovie }) store.Save(item);
        await Task.Delay(600);
        void Call(string name, params object?[] arguments) => typeof(MainWindow).GetMethod(name, BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, arguments);
        void Navigate(int category, string? series = null, string? kind = null, int? season = null) => Call("NavigateLibrary", category, series, kind, season);
        async Task Wait(Func<bool> ready)
        {
            var until = Stopwatch.StartNew();
            while (!ready() && until.ElapsedMilliseconds < 4000) await Task.Delay(25);
            check(ready(), "navigation finishes with the expected library cards");
        }
        LibraryBreadcrumb[] Crumbs(bool details = false) => ((System.Windows.Controls.ItemsControl)window.FindName(details ? "DetailBreadcrumbs" : "LibraryBreadcrumbs")).Items.Cast<LibraryBreadcrumb>().ToArray();
        void ClickCrumb(LibraryBreadcrumb crumb) => Call("BreadcrumbClick", window,
            new RoutedEventArgs(System.Windows.Controls.Button.ClickEvent, new System.Windows.Controls.Button { DataContext = crumb }));
        string Status(string name) => System.Windows.Automation.AutomationProperties.GetItemStatus((DependencyObject)window.FindName(name));
        Navigate(3); await Wait(() => cards.Count == 1 && cards.All(x => x.Card.Media.Kind == "Anime"));
        var categoryButton = (System.Windows.Controls.Button)window.FindName("ShowsLibraryNav");
        categoryButton.Focus(); Call("LibraryCategoryClick", categoryButton, new RoutedEventArgs());
        await Wait(() => cards.Count == 1 && cards[0].Card.Level == "series");
        check(!((System.Windows.Controls.TextBox)window.FindName("SearchBox")).IsKeyboardFocusWithin, "category navigation does not move the cursor into search");
        Navigate(3); await Wait(() => cards.Count == 1 && cards.All(x => x.Card.Media.Kind == "Anime"));
        check(Crumbs().Length == 0 && Status("AnimeLibraryNav") == "Selected", "Anime category excludes unavailable titles and is marked in the category bar rather than a trail");
        var status = (System.Windows.Controls.ComboBox)window.FindName("LibraryStatusFilter");
        Navigate(4); await Wait(() => cards.Count == 1 && cards[0].Card.Media.Id == animeMovie.Id);
        check(Status("UnavailableLibraryNav") == "Selected" && cards.All(x => !x.Card.Media.Available), "unavailable videos appear only in their separate library tab");
        // Search's type of title and status filters combine.
        var kinds = ((System.Windows.Controls.Panel)window.FindName("SearchKinds")).Children.OfType<System.Windows.Controls.RadioButton>().ToArray();
        Call("OpenSearch", false); kinds.Single(x => (string)x.Tag == "3").IsChecked = true;
        status.SelectedIndex = 1; await Wait(() => cards.Count == 1 && cards[0].Card.Media.Id == anime.Id);
        check(cards[0].Card.Poster is null, "artwork status combines with the type of title in Search");
        check(!status.Items.OfType<System.Windows.Controls.ComboBoxItem>().Any(item => Equals(item.Content, "Unavailable")),
            "availability is a separate tab rather than a status filter");
        status.SelectedIndex = 0; kinds[0].IsChecked = true;
        Navigate(2, LibraryIdentity.ShowKey(show), "Show"); await Wait(() => cards.Count == 3 && cards.All(x => x.Card.Level == "season"));
        check(Crumbs().Select(x => x.Label).SequenceEqual(["Shows", "Navigation Show"]) && Crumbs()[0].Separator == "", "show breadcrumb points to the season grid and starts at its category");
        Navigate(2, LibraryIdentity.ShowKey(show), "Show", 0); await Wait(() => cards.Count == 1 && cards[0].Card.Media.Id == special.Id);
        check(Crumbs().Last().Label == "Specials", "specials have an explicit clickable breadcrumb");
        Navigate(2, LibraryIdentity.ShowKey(show), "Show", -1); await Wait(() => cards.Count == 1 && cards[0].Card.Media.Id == unknown.Id);
        check(Crumbs().Last().Label == "Season unknown", "unknown seasons preserve their navigation identity");
        Navigate(2, LibraryIdentity.ShowKey(show), "Show", 1); await Wait(() => cards.Count == 1 && cards[0].Card.Media.Id == show.Id);
        Call("Select", show);
        check(Crumbs(true).Select(x => x.Label).SequenceEqual(["Shows", "Navigation Show", "Season 1", "Episode 1 · The Beginning"]), "episode details display the complete hierarchy from their category");
        window.UpdateLayout(); var clipped = BorderAudit.Find((System.Windows.Media.Visual)window.Content);
        check(clipped.Count == 0, "details breadcrumbs and disclosure outlines are not clipped" + string.Concat(clipped.Select(x => Environment.NewLine + "  " + x)));
        // Pebble buttons once took clicks only on their text: a press near the edge of Play went through to the page.
        var dead = ClickTargetAudit.Find((UIElement)window.Content);
        check(dead.Count == 0 && window.FindName("DetailPlay") is FrameworkElement { IsVisible: true },
            "details buttons take clicks right up to their edges" + string.Concat(dead.Select(x => Environment.NewLine + "  " + x)));
        ClickCrumb(Crumbs(true).Single(x => x.Level == "season"));
        await Wait(() => cards.Count == 1 && cards[0].Card.Media.Id == show.Id);
        check(((FrameworkElement)window.FindName("LibraryPage")).Visibility == Visibility.Visible && Crumbs().Last().Level == "season", "season breadcrumb returns from episode details to its grid");
        ClickCrumb(Crumbs().Single(x => x.Level == "show")); await Wait(() => cards.Count == 3 && cards.All(x => x.Card.Level == "season"));
        Call("LibraryNavClick", window, new RoutedEventArgs()); await Wait(() => cards.Count == 1 && cards[0].Card.Level == "series");
        check(Crumbs().Length == 0, "Library, clicked on the library, returns to the top of the category");
        Navigate(2, LibraryIdentity.ShowKey(show), "Show"); await Wait(() => cards.Count == 3 && cards.All(x => x.Card.Level == "season"));
        ClickCrumb(Crumbs().Single(x => x.Label == "Shows")); await Wait(() => cards.Count == 1 && cards[0].Card.Level == "series");
        var search = (System.Windows.Controls.TextBox)window.FindName("SearchBox");
        Call("OpenSearch", false); search.Text = "no matching title"; await Wait(() => cards.Count == 0);
        check(((FrameworkElement)window.FindName("NoResults")).Visibility == Visibility.Visible, "a search without matches says so");
        Call("LibraryCategoryClick", window.FindName("AllLibraryNav"), new RoutedEventArgs()); await Wait(() => cards.Count == 752);
        check(Crumbs().Length == 0 && Status("AllLibraryNav") == "Selected", "the All category lists every title, whatever Search holds");
        search.Clear();
        await CheckCategoryBar(window, check);
        await CheckThreadSelectors(window, check);
        CheckResourceLookups(window, check);
        CheckTvSetupTheme(store, check);
        CheckButtonFocusRings(check);
        await CheckThreadBarReleased(window, check);
        await CheckShortRail(window, check);
        await CheckPageTitles(window, check);
        await CheckCollapsedRail(window, check);
        await CheckScalings(window, check);
        Navigate(1); await Wait(() => cards.Count == 750 && cards.All(x => x.Card.Media.Kind == "Movie"));
        Call("Select", animeMovie);
        check(Crumbs(true).Select(x => x.Label).SequenceEqual(["Unavailable", "Navigation Anime Film"]), "unavailable film details link back to the unavailable tab");
        ClickCrumb(Crumbs(true).First()); await Wait(() => cards.Count == 1 && cards[0].Card.Media.Id == animeMovie.Id);
        Navigate(0); await Wait(() => cards.Count == 752);
    }

    // A window too short for the sidebar scrolls its navigation; Settings stays in view and the buttons keep their width.
    private static async Task CheckShortRail(MainWindow window, Action<bool, string> check)
    {
        var rail = (FrameworkElement)window.FindName("Rail");
        var scroll = (System.Windows.Controls.ScrollViewer)window.FindName("RailScroll");
        var home = (FrameworkElement)window.FindName("HomeNav");
        var settings = (FrameworkElement)window.FindName("SettingsNav");
        var (height, minimum, state) = (window.Height, window.MinHeight, window.WindowState);
        window.WindowState = WindowState.Normal; window.Height = 2000;
        await Dispatcher.Yield(DispatcherPriority.Render); window.UpdateLayout();
        var width = home.ActualWidth;
        // Well below the minimum height, so the navigation overflows whichever entries are listed.
        window.MinHeight = 280; window.Height = 280; scroll.ScrollToBottom();
        await Dispatcher.Yield(DispatcherPriority.Render); window.UpdateLayout();
        var bottom = settings.TranslatePoint(new Point(0, settings.ActualHeight), rail).Y;
        check(scroll.ScrollableHeight > 0 && settings.IsVisible && bottom <= rail.ActualHeight,
            $"a short window scrolls the sidebar and keeps Settings in view (scrollable {scroll.ScrollableHeight:0.#}, Settings bottom {bottom:0.#} of {rail.ActualHeight:0.#})");
        check(home.ActualWidth == width, $"sidebar buttons keep their width when its scroll bar appears ({width:0.#} -> {home.ActualWidth:0.#})");
        // The scroll bar runs down the 12 DIP inside the sidebar's edge, under the pearl's inner half, and keeps its presses:
        // the pearl can be caught only from the edge outwards. Without the bar, the whole pearl catches presses (CheckPearlDrag).
        var grip = (FrameworkElement)window.FindName("RailPearlGrip");
        var gripStart = grip.TranslatePoint(new Point(0, 0), rail).X;
        check(gripStart >= rail.ActualWidth - 1 - 0.01, $"the pearl leaves presses on the sidebar's scroll bar to it (grip from {gripStart:0.#}, bar to {rail.ActualWidth - 1:0.#})");
        scroll.ScrollToTop(); window.MinHeight = minimum; window.Height = height; window.WindowState = state;
        await Dispatcher.Yield(DispatcherPriority.Render); window.UpdateLayout();
    }

    // A thread selector shows its choice by lighting the thread under it: centred on the chosen word, covering it, on that row's
    // thread. Returns the choice it found and a description of anything wrong, or "".
    internal static (FrameworkElement? Chosen, string Problem) ThreadLit(ThreadBar bar)
    {
        var choices = ((System.Windows.Controls.Panel)bar.Content).Children.OfType<FrameworkElement>().Where(choice => choice.IsVisible).ToList();
        var chosen = choices.FirstOrDefault(choice => choice is System.Windows.Controls.Primitives.ToggleButton { IsChecked: true } || System.Windows.Automation.AutomationProperties.GetItemStatus(choice) == "Selected");
        var light = bar.Light;
        if (chosen is null || light is null) return (chosen, " (nothing chosen, or no light)");
        var padding = ((System.Windows.Controls.Control)chosen).Padding;
        var word = chosen.TranslatePoint(new Point(padding.Left, 0), bar).X; var wordWidth = chosen.ActualWidth - padding.Left - padding.Right;
        var at = light.TranslatePoint(new Point(0, light.ActualHeight / 2), bar);
        // The row's line hangs under its words, within the choices' own height: the first line below the chosen word's top.
        var top = chosen.TranslatePoint(new Point(0, 0), bar).Y;
        var thread = bar.Lines.Select(line => line + 0.5).Where(y => y > top).DefaultIfEmpty(double.NaN).Min();
        var fine = light.IsVisible && Math.Abs(at.X + light.ActualWidth / 2 - (word + wordWidth / 2)) < 1 && at.X <= word && at.X + light.ActualWidth >= word + wordWidth && Math.Abs(at.Y - thread) < 0.5;
        return (chosen, fine ? "" : $" (light {(light.IsVisible ? "at" : "hidden at")} {at.X:0.#},{at.Y:0.#}, {light.ActualWidth:0.#} wide; word at {word:0.#}, {wordWidth:0.#} wide; its thread at {thread:0.#})");
    }
    // A thread selector that has closed, or was never shown, is collected with its choices. Watching a choice's status registers
    // it with WPF for good, so a selector that kept watching after it unloaded would keep a closed dialog alive.
    private static async Task CheckThreadBarReleased(MainWindow window, Action<bool, string> check)
    {
        var host = (System.Windows.Controls.Panel)window.FindName("WindowRoot");
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        static ThreadBar Make()
        {
            var panel = new System.Windows.Controls.StackPanel { Orientation = System.Windows.Controls.Orientation.Horizontal };
            for (var i = 0; i < 3; i++)
            {
                var choice = new System.Windows.Controls.Button { Content = "Choice " + i };
                choice.SetResourceReference(FrameworkElement.StyleProperty, "ThreadOption");
                System.Windows.Automation.AutomationProperties.SetItemStatus(choice, i == 0 ? "Selected" : "");
                panel.Children.Add(choice);
            }
            // Shown, so it watches its choices, but invisible to the eye.
            return new ThreadBar { Content = panel, Opacity = 0 };
        }
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        static WeakReference Show(System.Windows.Controls.Panel host) { var bar = Make(); host.Children.Add(bar); return new WeakReference(bar); }
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        static void Close(System.Windows.Controls.Panel host, WeakReference shown) { if (shown.Target is UIElement bar) host.Children.Remove(bar); }
        [System.Runtime.CompilerServices.MethodImpl(System.Runtime.CompilerServices.MethodImplOptions.NoInlining)]
        static WeakReference NeverShown() => new(Make());
        var shown = Show(host); await Task.Delay(400);
        Close(host, shown); var never = NeverShown(); await Task.Delay(400);
        for (var i = 0; i < 3; i++) { GC.Collect(); GC.WaitForPendingFinalizers(); await Dispatcher.Yield(DispatcherPriority.Background); }
        check(!shown.IsAlive && !never.IsAlive, $"a closed or never-shown thread selector is collected (closed one {(shown.IsAlive ? "kept" : "collected")}, never-shown one {(never.IsAlive ? "kept" : "collected")})");
    }
    private static void CheckTvSetupTheme(LibraryStore store, Action<bool, string> check)
    {
        using var host = new PhoneRemoteHost(new()
        {
            Server = "http://127.0.0.1:1", PcName = "Test", HostKey = PersistentRooms.NewKey(), AppVersion = "1.0.0",
            Store = new LibraryPhoneStore(store), TvUpdateDirectory = null
        });
        var dialog = new TvSetupWindow(host, "192.168.1.24", 47830);
        try
        {
            var resources = Application.Current.Resources;
            var root = (System.Windows.Controls.DockPanel)dialog.Content;
            var footer = (System.Windows.Controls.DockPanel)root.Children[0];
            var content = (System.Windows.Controls.ScrollViewer)root.Children[1];
            var card = (Stone)content.Content;
            var panel = (System.Windows.Controls.StackPanel)card.Child;
            var title = (System.Windows.Controls.TextBlock)panel.Children[0];
            check(dialog.Style == resources[typeof(Window)] && dialog.Background == resources["Canvas"] &&
                dialog.Foreground == resources["Ink"] && title.Foreground == resources["Ink"] &&
                card.Background == resources["Surface"], "Samsung TV setup inherits the application window, text and card colors");
            var message = (System.Windows.Controls.TextBlock)footer.Children[1];
            message.Text = "Choose both certificate files.";
            panel.MinHeight = 810;
            root.Measure(new Size(460, 380));
            root.Arrange(new Rect(0, 0, 460, 380));
            root.UpdateLayout();
            check(dialog.SizeToContent == SizeToContent.Manual && dialog.Height <= dialog.MaxHeight &&
                content.ScrollableHeight > 0 && message.ActualHeight > 0 &&
                message.TranslatePoint(new Point(0, message.ActualHeight), root).Y <= root.ActualHeight + root.Margin.Top &&
                footer.ActualHeight >= message.ActualHeight, "short TV setup windows keep validation and Close outside the scrollable form");
        }
        finally { dialog.Close(); }
    }

    // Every style or brush the code looks up by name exists. Such a lookup fails silently, so a style removed or renamed in XAML
    // would leave a control the code builds unstyled, as the Downloads choice once was.
    private static void CheckResourceLookups(MainWindow window, Action<bool, string> check)
    {
        var keys = new HashSet<object>();
        void Add(ResourceDictionary dictionary) { foreach (var key in dictionary.Keys) keys.Add(key); foreach (var merged in dictionary.MergedDictionaries) Add(merged); }
        void Walk(object node)
        {
            if (node is FrameworkElement element) Add(element.Resources);
            if (node is DependencyObject parent) foreach (var child in LogicalTreeHelper.GetChildren(parent)) Walk(child);
        }
        Add(Application.Current.Resources); Walk(window);
        var used = Directory.EnumerateFiles("src/BlackPearl.Desktop", "*.cs", SearchOption.AllDirectories)
            .SelectMany(file => System.Text.RegularExpressions.Regex.Matches(File.ReadAllText(file), @"(?:SetResourceReference\([A-Za-z.]*Property, |FindResource\(|TryFindResource\()""([^""]+)""").Select(match => match.Groups[1].Value))
            .Distinct().ToList();
        var missing = used.Where(key => !keys.Contains(key)).ToList();
        check(used.Count > 10 && missing.Count == 0, $"every resource the code looks up by name exists ({used.Count} looked up{(missing.Count > 0 ? "; missing: " + string.Join(", ", missing) : "")})");
    }
    // Each button style draws a focus ring the shape of its button: the round ring on pebbles (a tighter one on chips), the square
    // one on every template of its own. A style inherits both from its base style, so one with its own template and no ring
    // of its own once took the round ring. The app also takes off any focus visual that isn't one of its rings, which once hid
    // the round ring altogether.
    private static void CheckButtonFocusRings(Action<bool, string> check)
    {
        var resources = Application.Current.Resources;
        var soft = (Style)resources["SoftFocusRing"]; var chip = (Style)resources["ChipFocusRing"]; var square = (Style)resources["FocusRing"];
        var softTemplates = new object?[] { Effective((Style)resources[typeof(System.Windows.Controls.Button)], System.Windows.Controls.Control.TemplateProperty), resources["PebbleTemplate"] };
        static object? Effective(Style? style, DependencyProperty property)
        {
            for (; style is not null; style = style.BasedOn)
                if (style.Setters.OfType<Setter>().FirstOrDefault(setter => setter.Property == property) is { } setter) return setter.Value;
            return null;
        }
        var wrong = new List<string>(); var count = 0;
        foreach (var key in resources.Keys)
        {
            if (resources[key] is not Style { TargetType: var type } style || !typeof(System.Windows.Controls.Button).IsAssignableFrom(type)) continue;
            var ring = Effective(style, FrameworkElement.FocusVisualStyleProperty) as Style;
            if (ring is null) continue; // a style that sets no ring (the caption buttons) shows none
            count++;
            // A pebble smaller than a button (a chip) is rounder, and its ring follows its tighter corners.
            var pebble = softTemplates.Contains(Effective(style, System.Windows.Controls.Control.TemplateProperty));
            var expected = !pebble ? square : Effective(style, BlackPearl.Desktop.Pebble.RadiusProperty) is double radius && radius < 16 ? chip : soft;
            if (!ReferenceEquals(ring, expected) || !BlackPearl.Desktop.App.IsAppFocusRing(ring)) wrong.Add(key is Type t ? t.Name : key.ToString()!);
        }
        check(count > 10 && wrong.Count == 0, $"every button style has the focus ring of its shape, which the app keeps ({count} styles{(wrong.Count > 0 ? "; wrong: " + string.Join(", ", wrong) : "")})");
    }
    // Every pick-one selector is the thread selector: Settings' sections, the plugin view and Search's type of title light the
    // thread under their choice and move the light when it changes. Settings' sections wrap in a narrow window, each row on its
    // own thread.
    private static async Task CheckThreadSelectors(MainWindow window, Action<bool, string> check)
    {
        void Call(string name, params object?[] arguments) => typeof(MainWindow).GetMethods(BindingFlags.NonPublic | BindingFlags.Instance).First(m => m.Name == name && m.GetParameters().Length == arguments.Length).Invoke(window, arguments);
        // Long enough for a glide to finish after a section's page has laid itself out.
        async Task Settle() { await Task.Delay(900); await Dispatcher.Yield(DispatcherPriority.ContextIdle); window.UpdateLayout(); }
        ThreadBar BarOf(string name) { DependencyObject? at = (DependencyObject)window.FindName(name); while (at is not null and not ThreadBar) at = LogicalTreeHelper.GetParent(at); return (ThreadBar)at!; }
        void Lit(ThreadBar bar, string what, string expected)
        {
            var (chosen, problem) = ThreadLit(bar);
            var label = chosen is System.Windows.Controls.ContentControl { Content: var content } ? content?.ToString() : null;
            check(problem == "" && label?.StartsWith(expected) == true, $"{what}: the thread is lit under {expected} (under {label ?? "nothing"}){problem}");
        }
        Call("LoadPreferences"); Call("ShowPage", "Settings"); Call("ShowPreferenceSection", "Playback"); await Settle();
        var sections = BarOf("PreferenceSections");
        Lit(sections, "Settings", "Playback");
        Call("ShowPreferenceSection", "Plugins"); await Settle();
        Lit(sections, "Settings", "Plugins");
        var plugins = BarOf("InstalledPluginsView");
        ((System.Windows.Controls.RadioButton)window.FindName("AvailablePluginsView")).IsChecked = true; await Settle();
        Lit(plugins, "The plugin view", "Available");
        ((System.Windows.Controls.RadioButton)window.FindName("InstalledPluginsView")).IsChecked = true; await Settle();
        Lit(plugins, "The plugin view", "Installed");
        // A narrow window wraps the sections: each row has its own thread, and the light sits on the chosen one's row.
        var wide = window.Width; window.Width = window.MinWidth; Call("ShowPreferenceSection", "Updates"); await Settle();
        var rows = ((System.Windows.Controls.Panel)sections.Content).Children.OfType<FrameworkElement>().Select(tab => Math.Round(tab.TranslatePoint(new Point(0, 0), sections).Y)).Distinct().Count();
        check(rows > 1 && sections.Lines.Count == rows, $"wrapped sections have a line for each row ({rows} rows, {sections.Lines.Count} lines)");
        Lit(sections, "Wrapped Settings", "Updates");
        window.Width = wide; await Settle();
        Call("ShowPage", "Library"); Call("OpenSearch", false); await Settle();
        var kinds = BarOf("SearchKinds");
        var shows = ((System.Windows.Controls.Panel)window.FindName("SearchKinds")).Children.OfType<System.Windows.Controls.RadioButton>().Single(kind => (string)kind.Tag == "2");
        var all = ((System.Windows.Controls.Panel)window.FindName("SearchKinds")).Children.OfType<System.Windows.Controls.RadioButton>().Single(kind => (string)kind.Tag == "0");
        all.IsChecked = true; await Settle();
        Lit(kinds, "Search", "All videos");
        shows.IsChecked = true; await Settle();
        Lit(kinds, "Search", "Shows");
        // Search shows its own count, which dims while a search runs and rolls to the new number like the library's.
        if (window.FindName("SearchResultCount") is not RollingText searchCount) { check(false, "Search's count is a rolling count"); }
        else
        {
            var libraryCount = (RollingText)window.FindName("ResultCount");
            IEnumerable<System.Windows.Controls.TextBlock> Blocks(DependencyObject node) => Enumerable.Range(0, System.Windows.Media.VisualTreeHelper.GetChildrenCount(node))
                .Select(i => System.Windows.Media.VisualTreeHelper.GetChild(node, i)).SelectMany(child => child is System.Windows.Controls.TextBlock block ? [block] : Blocks(child));
            double Shade() => ((UIElement)searchCount.Child).Opacity;
            libraryCount.Text = "218 items"; await Settle();
            libraryCount.ShowPending("Searching…"); await Task.Delay(400);
            check(Shade() < 0.6 && searchCount.Text == "218 items", $"Search's count dims and keeps its number while a search runs (at {Shade():0.##})");
            libraryCount.Text = "242 items"; window.UpdateLayout();
            var rolling = Blocks(searchCount).Where(block => block.IsVisible).GroupBy(System.Windows.Media.VisualTreeHelper.GetParent).Count(piece => piece.Count() > 1);
            if (SystemParameters.ClientAreaAnimation) check(rolling == 2, $"Search's count rolls the digits that change ({rolling} rolling)");
            await Settle();
            var shown = string.Concat(Blocks(searchCount).Where(block => block.IsVisible && block.Opacity > 0.5).Select(block => block.Text));
            check(Shade() == 1 && shown == "242 items", $"Search's count settles on the new number at full strength (shows \"{shown}\" at {Shade():0.##})");
        }
        all.IsChecked = true; await Settle();
        Call("NavigateLibrary", 0, null, null, null); await Settle();
    }
    // The library's categories are words on a thread at the top of the Library page; the stretch of thread under the current one
    // is lit and glides to the next. The pearl stays on the sidebar alone.
    private static async Task CheckCategoryBar(MainWindow window, Action<bool, string> check)
    {
        void Call(string name, params object?[] arguments) => typeof(MainWindow).GetMethod(name, BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, arguments);
        var categories = (ThreadBar)window.FindName("LibraryCategoryBar");
        var glow = categories.Light!;
        async Task Settle() { await Task.Delay(400); await Dispatcher.Yield(DispatcherPriority.ContextIdle); window.UpdateLayout(); }
        string Under(string name) => ((FrameworkElement)window.FindName(name)) is var chosen && ThreadLit(categories) is var lit && lit.Chosen == chosen ? lit.Problem : $" (lit under {lit.Chosen?.Name ?? "nothing"} rather than {name})";
        int Pearls() => Descendants(window).OfType<System.Windows.Controls.ContentControl>().Count(element => element.IsVisible && element.Style == window.FindResource("Pearl"));
        static IEnumerable<DependencyObject> Descendants(DependencyObject node) => Enumerable.Range(0, System.Windows.Media.VisualTreeHelper.GetChildrenCount(node))
            .Select(i => System.Windows.Media.VisualTreeHelper.GetChild(node, i)).SelectMany(child => Descendants(child).Prepend(child));
        Call("NavigateLibrary", 0, null, null, null); await Settle();
        check(Pearls() == 1, $"the Library page shows one pearl, on the sidebar ({Pearls()} shown)");
        check(categories.IsVisible && categories.TranslatePoint(new Point(0, 0), (FrameworkElement)window.FindName("LibraryPage")).Y < 1, "the categories sit at the top of the Library page");
        // The poster grid reaches 6 DIP past the page edge for its cards' padding, so the artwork itself lines up with the page edge.
        var first = ((FrameworkElement)window.FindName("AllLibraryNav")).TranslatePoint(new Point(0, 0), (FrameworkElement)window.FindName("LibraryPage")).X;
        check(Math.Abs(first) < 0.5, $"the first category starts at the page edge, in line with the artwork below ({first:0.#})");
        // A category's count is part of its label: the word's size and ink, so it reads as one label and brightens with it.
        foreach (var name in new[] { "MissingLibraryCount", "UnmatchedLibraryCount" })
        {
            var number = (System.Windows.Documents.Run)window.FindName(name); var label = (System.Windows.Controls.TextBlock)number.Parent;
            check(number.FontSize == label.FontSize && number.FontFamily.Equals(label.FontFamily) && Equals(number.Foreground, label.Foreground),
                $"{name} is part of its label, in the word's size and ink ({number.FontSize} against {label.FontSize})");
        }
        var under = Under("AllLibraryNav");
        check(under == "", "the light is under All" + under);
        // The light travels, always forward, rather than jumping, and stays on its line as it goes, narrowing into a bead as it
        // speeds up and opening out under the word it reaches.
        var rolled = new List<double>(); var widths = new List<double>(); var onThread = true;
        Call("LibraryCategoryClick", window.FindName("MoviesLibraryNav"), new RoutedEventArgs());
        for (var until = DateTime.UtcNow.AddMilliseconds(500); DateTime.UtcNow < until;)
        {
            await Task.Delay(12); window.UpdateLayout();
            var at = glow.TranslatePoint(new Point(glow.ActualWidth / 2, glow.ActualHeight / 2), categories);
            rolled.Add(at.X); widths.Add(glow.ActualWidth); onThread &= Math.Abs(at.Y - (categories.Lines[0] + 0.5)) < 0.5;
        }
        var end = rolled[^1];
        if (SystemParameters.ClientAreaAnimation)
        {
            // Its width is laid out in whole device pixels, so while it squishes in place its centre can sway by half of one.
            var sway = 0.5 / System.Windows.Media.VisualTreeHelper.GetDpi(categories).PixelsPerDip + 0.01;
            check(rolled.Any(x => x > 30 && x < end - 10) && rolled.Zip(rolled.Skip(1)).All(pair => pair.Second >= pair.First - sway) && onThread,
                $"the light travels to the category chosen ({string.Join(", ", rolled.Distinct().Take(10).Select(x => x.ToString("0")))})");
            // It narrows as it moves, never standing still to do it: to a bead between the words, and full width under each. It is
            // a bead only at the instant it is halfway, which the samples rarely catch, so the check asks for half either width.
            var narrowest = widths.IndexOf(widths.Min());
            var still = widths.Where((width, i) => width < widths[0] - 2 && rolled[i] <= rolled[0] + sway).Count();
            check(widths[narrowest] <= Math.Min(widths[0], widths[^1]) / 2 && rolled[narrowest] > rolled[0] + 10 && rolled[narrowest] < end - 10 && still == 0 && widths[^1] > 40 && widths[0] > 20,
                $"the light narrows as it travels and opens out under the word (from {widths[0]:0} wide, {widths[narrowest]:0} at {rolled[narrowest]:0} on the way, {widths[^1]:0} at the end; {still} narrowed standing still)");
        }
        await Settle();
        under = Under("MoviesLibraryNav");
        check(under == "", "the light settles under the category chosen" + under);
        Call("OpenSearch", false); await Settle();
        check(!categories.IsVisible, "Search hides the categories");
        Call("LibraryNavClick", window, new RoutedEventArgs()); await Settle();
        under = Under("AllLibraryNav");
        check(categories.IsVisible && under == "", "Library leaves Search for All, and the light is placed again when the categories return" + under);
    }

    // The pearl can be dragged along the sidebar's edge: the entry it points at lights up, and letting go there opens that page.
    // Starts on Queues, with the pearl resting beside it.
    private static async Task CheckPearlDrag(MainWindow window, Action<bool, string> check, Func<string, string> pearled)
    {
        object? Call(string name, params object?[] arguments) => typeof(MainWindow).GetMethod(name, BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, arguments);
        string Page() => (string)typeof(MainWindow).GetField("currentPage", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!;
        var layer = (FrameworkElement)window.FindName("RailPearlLayer");
        var pearl = (FrameworkElement)window.FindName("RailPearl");
        Point Middle(FrameworkElement element) => element.TranslatePoint(new Point(element.ActualWidth / 2, element.ActualHeight / 2), layer);
        static bool Aimed(DependencyObject entry) => SideRail.GetAimed(entry);
        var queues = (FrameworkElement)window.FindName("QueuesNav"); var settings = (FrameworkElement)window.FindName("SettingsNav");
        var home = (FrameworkElement)window.FindName("HomeNav");
        // Only the pearl takes the pointer: the layer it lies on lets clicks through to the sidebar's entries.
        DependencyObject? HitAt(Point at) => (layer.InputHitTest(at) as DependencyObject);
        static bool Within(DependencyObject? hit, DependencyObject owner) { for (; hit is not null; hit = System.Windows.Media.VisualTreeHelper.GetParent(hit)) if (hit == owner) return true; return false; }
        var homeMiddle = Middle(home);
        check(Within(HitAt(Middle(pearl)), pearl), "the pearl takes the pointer");
        // With no scroll bar in the sidebar, the whole pearl and a little round it can be caught (CheckShortRail has the other case).
        check(Within(HitAt(Middle(pearl) - new Vector(9, 0)), pearl) && Within(HitAt(Middle(pearl) + new Vector(9, 9)), pearl), "the pearl can be caught on either side of the sidebar's edge");
        var homeHit = window.InputHitTest(layer.TranslatePoint(homeMiddle, window)) as DependencyObject;
        check(Within(homeHit, home) && !Within(homeHit, layer), "the pearl's layer lets clicks through to the sidebar's entries");
        // A press that hardly moves is not a drag, and opens nothing.
        var start = Middle(pearl);
        Call("HoldRailPearl", start); Call("DragRailPearl", start + new Vector(0, 1)); Call("DropRailPearl");
        check(Page() == "Queues" && !Aimed(queues), $"a click on the pearl opens nothing (on {Page()})");
        // Dragged down to Settings, the pearl follows and Settings lights up; past the last entry it stops at it.
        Call("HoldRailPearl", start);
        var target = Middle(settings);
        Call("DragRailPearl", new Point(start.X, (start.Y + target.Y) / 2 + 3));
        var halfway = Middle(pearl).Y;
        check(Math.Abs(halfway - ((start.Y + target.Y) / 2 + 3)) < 0.5, $"the held pearl follows the pointer (at {halfway:0.#}, pointer {(start.Y + target.Y) / 2 + 3:0.#})");
        Call("DragRailPearl", new Point(start.X, target.Y + 200));
        check(Math.Abs(Middle(pearl).Y - target.Y) < 0.5 && Aimed(settings) && !Aimed(queues),
            $"the pearl stops at the last entry and lights it up (at {Middle(pearl).Y:0.#}, Settings {target.Y:0.#})");
        Call("DropRailPearl");
        check(Page() == "Settings" && !Aimed(settings), $"letting go of the pearl on Settings opens Settings (on {Page()})");
        for (var until = DateTime.UtcNow.AddMilliseconds(1500); DateTime.UtcNow < until && pearled("SettingsNav") != "";) { await Task.Delay(50); window.UpdateLayout(); }
        var placed = pearled("SettingsNav");
        check(placed == "", "the dropped pearl settles beside the page it opened" + placed);
        // Escape while dragging puts it back without opening anything.
        start = Middle(pearl);
        Call("HoldRailPearl", start); Call("DragRailPearl", new Point(start.X, homeMiddle.Y));
        check(Aimed(home), "the pearl dragged up to Home lights it up");
        check((bool)Call("CancelPearlDrag")!, "Escape drops a held pearl");
        check(Page() == "Settings" && !Aimed(home), $"a cancelled drag opens nothing (on {Page()})");
        for (var until = DateTime.UtcNow.AddMilliseconds(1500); DateTime.UtcNow < until && pearled("SettingsNav") != "";) { await Task.Delay(50); window.UpdateLayout(); }
        placed = pearled("SettingsNav");
        check(placed == "", "a cancelled drag rolls the pearl back to the current page" + placed);
        Call("ShowPage", "Queues"); await Task.Delay(450); window.UpdateLayout();
    }

    // A pebble's shadow reaches outside the button. At 175% layout rounding left the pebble's template a fraction of a pixel
    // wider than the button, and WPF clipped it to the button: a hard edge cut its shadow along the right and bottom. Draws
    // pebbles with a few labels on white at the given scaling, in the window's type, and reads the page just outside each
    // one's bottom and right edges.
    internal static bool PebbleShadowWhole(double scale, System.Windows.Controls.ControlTemplate? template = null) =>
        new[] { "Details", "Play", "Watch together", "Add to queue", "Resume", "Copy code" }.All(label => PebbleShadowWhole(scale, label, template));
    private static bool PebbleShadowWhole(double scale, string label, System.Windows.Controls.ControlTemplate? template)
    {
        var button = new System.Windows.Controls.Button { Content = label, Height = 44, Padding = new Thickness(18, 0, 18, 0), Margin = new Thickness(0),
            Background = new System.Windows.Media.SolidColorBrush(System.Windows.Media.Color.FromRgb(0xE8, 0xE8, 0xE8)) };
        if (template is not null) button.Template = template;
        var row = new System.Windows.Controls.StackPanel { Orientation = System.Windows.Controls.Orientation.Horizontal };
        row.Children.Add(button);
        var host = new System.Windows.Controls.Border { Background = System.Windows.Media.Brushes.White, Padding = new Thickness(40), UseLayoutRounding = true, Child = row };
        System.Windows.Documents.TextElement.SetFontFamily(host, new System.Windows.Media.FontFamily("Segoe UI")); System.Windows.Documents.TextElement.SetFontSize(host, 14);
        System.Windows.Media.VisualTreeHelper.SetRootDpi(host, new DpiScale(scale, scale));
        var size = new Size(400, 200);
        host.Measure(size); host.Arrange(new Rect(size)); host.UpdateLayout();
        var bitmap = new System.Windows.Media.Imaging.RenderTargetBitmap((int)Math.Ceiling(size.Width * scale), (int)Math.Ceiling(size.Height * scale), 96 * scale, 96 * scale, System.Windows.Media.PixelFormats.Pbgra32);
        bitmap.Render(host);
        var pixels = new byte[bitmap.PixelWidth * bitmap.PixelHeight * 4]; bitmap.CopyPixels(pixels, bitmap.PixelWidth * 4, 0);
        byte Green(double x, double y) => pixels[((int)(y * scale) * bitmap.PixelWidth + (int)(x * scale)) * 4 + 1];
        var box = button.TransformToAncestor(host).TransformBounds(new Rect(button.RenderSize));
        // The shadow darkens the white page just below the pebble and just past its right end; cut off, the page stays white.
        return Green(box.X + box.Width / 2, box.Bottom + 3) < 245 && Green(box.Right + 1.5, box.Y + box.Height * 0.75) < 250;
    }
    // The sidebar folds into a strip of icons, with each icon named in a tooltip, and unfolds again.
    private static async Task CheckCollapsedRail(MainWindow window, Action<bool, string> check)
    {
        void Call(string name, params object?[] arguments) => typeof(MainWindow).GetMethod(name, BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, arguments);
        var rail = (FrameworkElement)window.FindName("Rail");
        var home = (System.Windows.Controls.Button)window.FindName("HomeNav");
        var label = ((System.Windows.Controls.Panel)home.Content).Children[1];
        var icon = (FrameworkElement)((System.Windows.Controls.Panel)home.Content).Children[0];
        var content = (FrameworkElement)window.FindName("ContentArea");
        var expanded = content.ActualWidth;
        var logo = (FrameworkElement)window.FindName("RailLogo");
        var toggle = (FrameworkElement)window.FindName("RailToggle");
        var toggleAt = toggle.TranslatePoint(new Point(0, 0), rail); var logoAt = logo.TranslatePoint(new Point(0, 0), rail);
        check(logoAt.X >= toggleAt.X + toggle.ActualWidth && Math.Abs(logoAt.Y + logo.ActualHeight / 2 - (toggleAt.Y + toggle.ActualHeight / 2)) < 1,
            $"an open sidebar shows the logo beside its toggle, on one row (logo {logoAt}, toggle {toggleAt})");
        // The pearl on the sidebar's edge marks the current page, and rolls to the next one.
        var pearl = (FrameworkElement)window.FindName("RailPearl");
        string Pearled(string entry)
        {
            var target = (FrameworkElement)window.FindName(entry);
            var centre = pearl.TranslatePoint(new Point(pearl.ActualWidth / 2, pearl.ActualHeight / 2), rail);
            var middle = target.TranslatePoint(new Point(0, target.ActualHeight / 2), rail).Y;
            return pearl.IsVisible && Math.Abs(centre.X - (rail.ActualWidth - 0.5)) < 0.5 && Math.Abs(centre.Y - middle) < 1 ? ""
                : $" (pearl {(pearl.IsVisible ? "shown" : "hidden")} at {centre.X:0.#},{centre.Y:0.#}; edge {rail.ActualWidth - 0.5:0.#}, entry middle {middle:0.#})";
        }
        var page = (string)typeof(MainWindow).GetField("currentPage", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!;
        // The roll starts once the new page has laid itself out, which takes longer on a busy machine, so the checks wait for it to land.
        Call("ShowPage", "Home");
        for (var until = DateTime.UtcNow.AddMilliseconds(1500); DateTime.UtcNow < until && Pearled("HomeNav") != "";) { await Task.Delay(50); window.UpdateLayout(); }
        var placed = Pearled("HomeNav");
        check(placed == "", "the pearl sits on the sidebar's edge beside the current page" + placed);
        Call("ShowPage", "Queues");
        for (var until = DateTime.UtcNow.AddMilliseconds(1500); DateTime.UtcNow < until && Pearled("QueuesNav") != "";) { await Task.Delay(50); window.UpdateLayout(); }
        placed = Pearled("QueuesNav");
        check(placed == "", "the pearl rolls to the page opened" + placed);
        // Watch rooms is the widest entry, so selecting it or leaving it changes the width of the sidebar's content by its bold
        // label. That scroll event once put the pearl straight beside the new page, so it never rolled there or back.
        if (SystemParameters.ClientAreaAnimation)
            foreach (var (next, entry) in new[] { ("Rooms", "RoomNav"), ("Queues", "QueuesNav") })
            {
                double Centre() => pearl.TranslatePoint(new Point(0, pearl.ActualHeight / 2), rail).Y;
                var target = (FrameworkElement)window.FindName(entry);
                var from = Centre(); var to = target.TranslatePoint(new Point(0, target.ActualHeight / 2), rail).Y;
                var path = new List<double>();
                Call("ShowPage", next);
                for (var until = DateTime.UtcNow.AddMilliseconds(1500); DateTime.UtcNow < until && Pearled(entry) != "";) { await Task.Delay(8); window.UpdateLayout(); path.Add(Centre()); }
                var between = path.Count(y => Math.Abs(y - from) > 1 && Math.Abs(y - to) > 1);
                placed = Pearled(entry);
                check(between > 0 && placed == "", $"the pearl rolls to {next}, passing between the entries ({string.Join(", ", path.Select(y => y.ToString("0")))})" + placed);
            }
        await CheckPearlDrag(window, check, Pearled);
        check(Math.Abs(toggleAt.X - toggleAt.Y) < 0.5, $"the toggle sits as far from the sidebar's top as from its side ({toggleAt})");
        // Folding glides: the sidebar narrows and the entries move down for the logo a step at a time, while the toggle stays put.
        // A sidebar icon is cut off when its glyph runs past the room its button gives its content.
        var cut = new List<string>();
        IEnumerable<string> Cut() => RailEntries().Where(entry => entry.IsVisible).Select(entry =>
        {
            var presenter = (FrameworkElement)System.Windows.Media.VisualTreeHelper.GetChild(System.Windows.Media.VisualTreeHelper.GetChild(entry, 0), 2);
            var glyph = (System.Windows.Controls.TextBlock)((System.Windows.Controls.Panel)((System.Windows.Controls.Button)entry).Content).Children[0];
            var room = presenter.TranslatePoint(new Point(presenter.ActualWidth, 0), rail).X;
            var end = glyph.TranslatePoint(new Point(glyph.FontSize, 0), rail).X;
            return end > room + 0.01 ? $"{entry.Name} at {rail.ActualWidth:0.#} wide: glyph ends {end:0.#}, room ends {room:0.#}" : null;
        }).Append(PlayerCut()).OfType<string>();
        // The Return to player button's disc is cut off when it is wider than the room the button leaves its content.
        var player = (System.Windows.Controls.Button)window.FindName("NowPlayingButton"); var disc = (FrameworkElement)window.FindName("NowPlayingDisc");
        var playerShown = player.Visibility; player.Visibility = Visibility.Visible; window.UpdateLayout();
        // The app hides the button again whenever it refreshes with nothing playing, so each look shows it first.
        string? PlayerCut()
        {
            if (player.Visibility != Visibility.Visible) { player.Visibility = Visibility.Visible; window.UpdateLayout(); }
            if (!disc.IsVisible) return "NowPlayingDisc hidden";
            var presenter = (FrameworkElement)System.Windows.Media.VisualTreeHelper.GetParent((DependencyObject)player.Content);
            double left = presenter.TranslatePoint(new Point(0, 0), rail).X, room = presenter.TranslatePoint(new Point(presenter.ActualWidth, 0), rail).X;
            double start = disc.TranslatePoint(new Point(0, 0), rail).X, end = disc.TranslatePoint(new Point(disc.ActualWidth, 0), rail).X;
            return start < left - 0.01 || end > room + 0.01 ? $"NowPlayingDisc at {rail.ActualWidth:0.##} wide: disc {start:0.##} to {end:0.##}, room {left:0.##} to {room:0.##}" : null;
        }
        async Task<(List<double> Widths, List<double> Tops, bool Still)> Fold(bool collapsed)
        {
            var widths = new List<double>(); var tops = new List<double>(); var still = true;
            Call("SetRailCollapsed", collapsed);
            for (var until = DateTime.UtcNow.AddMilliseconds(700); DateTime.UtcNow < until;)
            {
                await Task.Delay(12); window.UpdateLayout();
                widths.Add(rail.ActualWidth); tops.Add(home.TranslatePoint(new Point(0, 0), rail).Y);
                still &= toggle.TranslatePoint(new Point(0, 0), rail) == toggleAt;
                cut.AddRange(Cut());
            }
            return (widths, tops, still);
        }
        static bool Steady(List<double> values, int direction) => values.Zip(values.Skip(1)).All(pair => (pair.Second - pair.First) * direction >= -0.01);
        var folding = await Fold(true);
        if (SystemParameters.ClientAreaAnimation)
            check(folding.Widths.Any(width => width > 64 && width < 212) && Steady(folding.Widths, -1) && Steady(folding.Tops, 1),
                $"folding narrows the sidebar and moves its entries smoothly ({string.Join(", ", folding.Widths.Distinct().Take(12).Select(width => width.ToString("0")))})");
        check(folding.Still, "the toggle stays in its spot while the sidebar folds");
        placed = Pearled("QueuesNav");
        check(placed == "", "the pearl stays on the edge of a folded sidebar" + placed);
        Call("ShowPage", "Home"); await Task.Delay(450); window.UpdateLayout();
        // Icon glyphs are an em square drawn from the left of their box.
        var glyphMiddle = icon.TranslatePoint(new Point(((System.Windows.Controls.TextBlock)icon).FontSize / 2, 0), rail).X;
        var logoMiddle = logo.TranslatePoint(new Point(logo.ActualWidth / 2, 0), rail).X;
        check(rail.ActualWidth == 64 && !label.IsVisible && !((FrameworkElement)window.FindName("RailBrandName")).IsVisible,
            $"a collapsed sidebar is a strip of icons ({rail.ActualWidth:0.#} wide)");
        check(logo.IsVisible && Math.Abs(logoMiddle - glyphMiddle) < 1,
            $"a collapsed sidebar keeps the logo, centred over its icons (logo middle {logoMiddle:0.#}, icon middle {glyphMiddle:0.#})");
        var discCut = PlayerCut(); var discMiddle = disc.TranslatePoint(new Point(disc.ActualWidth / 2, 0), rail).X;
        check(discCut is null && Math.Abs(discMiddle - glyphMiddle) < 1,
            $"a collapsed sidebar shows the whole Return to player disc, centred over its icons ({discCut ?? "whole"}; disc middle {discMiddle:0.##}, icon middle {glyphMiddle:0.##})");
        var foldedLogo = logo.TranslatePoint(new Point(0, 0), rail);
        check(toggle.IsVisible && toggle.TranslatePoint(new Point(0, 0), rail) == toggleAt && foldedLogo.Y >= toggleAt.Y + toggle.ActualHeight,
            $"folding leaves the toggle in its spot and drops the logo under it (toggle {toggle.TranslatePoint(new Point(0, 0), rail)}, was {toggleAt}; logo {foldedLogo})");
        check(Math.Abs(glyphMiddle - (rail.ActualWidth - 1) / 2) < 1, $"a collapsed sidebar centres its icons in the strip ({glyphMiddle:0.#} in {rail.ActualWidth - 1:0.#})");
        var toggleMiddle = toggle.TranslatePoint(new Point(toggle.ActualWidth / 2, 0), rail).X;
        check(Math.Abs(toggleMiddle - glyphMiddle) < 1, $"the toggle lines up with the icons ({toggleMiddle:0.#}, {glyphMiddle:0.#})");
        check(Equals(home.ToolTip, "Home") && content.ActualWidth > expanded, "collapsed icons name themselves and the page gains the width");
        // The fold ends by taking the faded words out of the layout; the icons must not move when it does.
        var scale = System.Windows.Media.VisualTreeHelper.GetDpi(rail).PixelsPerDip;
        (int Width, byte[] Pixels) Shoot()
        {
            window.UpdateLayout();
            var shot = new System.Windows.Media.Imaging.RenderTargetBitmap((int)Math.Round(rail.ActualWidth * scale), (int)Math.Round(rail.ActualHeight * scale), 96 * scale, 96 * scale, System.Windows.Media.PixelFormats.Pbgra32);
            shot.Render(rail); var pixels = new byte[shot.PixelWidth * shot.PixelHeight * 4]; shot.CopyPixels(pixels, shot.PixelWidth * 4, 0);
            return (shot.PixelWidth, pixels);
        }
        string Ink((int Width, byte[] Pixels) shot, FrameworkElement entry)
        {
            var at = entry.TranslatePoint(new Point(0, 0), rail);
            int left = (int)(at.X * scale), top = (int)(at.Y * scale), right = (int)((at.X + entry.ActualWidth) * scale), bottom = (int)((at.Y + entry.ActualHeight) * scale);
            int Pixel(int x, int y) => BitConverter.ToInt32(shot.Pixels, (y * shot.Width + x) * 4);
            var ground = Pixel(left + 1, top + 1); int x0 = int.MaxValue, y0 = int.MaxValue, x1 = -1, y1 = -1;
            for (var y = top; y < bottom; y++) for (var x = left; x < right; x++)
                if (Pixel(x, y) != ground) { x0 = Math.Min(x0, x); y0 = Math.Min(y0, y); x1 = Math.Max(x1, x); y1 = Math.Max(y1, y); }
            return $"{x0},{y0}-{x1},{y1}";
        }
        Call("ShowRailText", true); var before = Shoot();
        Call("ShowRailText", false); var after = Shoot();
        var moved = RailEntries().Where(entry => entry.IsVisible && Ink(before, entry) != Ink(after, entry)).Select(entry => $"{entry.Name} {Ink(before, entry)} -> {Ink(after, entry)}").ToList();
        check(moved.Count == 0, "the icons stay put as the folded sidebar takes out its words" + (moved.Count > 0 ? $" (moved: {string.Join("; ", moved)})" : ""));
        IEnumerable<FrameworkElement> RailEntries() => new[] { "HomeNav", "SearchNav", "LibraryNav", "QueuesNav", "RoomNav", "SettingsNav" }.Select(name => (FrameworkElement)window.FindName(name));
        var unfolding = await Fold(false);
        if (SystemParameters.ClientAreaAnimation)
            check(unfolding.Widths.Any(width => width > 64 && width < 212) && Steady(unfolding.Widths, 1) && Steady(unfolding.Tops, -1),
                "unfolding widens the sidebar and moves its entries back smoothly");
        check(unfolding.Still, "the toggle stays in its spot while the sidebar unfolds");
        check(cut.Count == 0, "no sidebar icon is cut off, folded, open or in between" + (cut.Count > 0 ? $" ({string.Join("; ", cut.Distinct().Take(4))})" : ""));
        check(rail.ActualWidth == 212 && label.IsVisible && label.Opacity == 1 && home.ToolTip is null && content.ActualWidth == expanded, "the sidebar expands back to its labels");
        check(toggle.TranslatePoint(new Point(0, 0), rail) == toggleAt && logo.TranslatePoint(new Point(0, 0), rail) == logoAt, "unfolding leaves the toggle in its spot and puts the logo back beside it");
        player.Visibility = playerShown;
        Call("ShowPage", page); await Dispatcher.Yield(DispatcherPriority.Render);
    }

    // The item count rolls to a new number: only the digits that differ move, and it settles exactly where plain text would be.
    private static async Task CheckRollingCount(MainWindow window, RollingText count, Action<bool, string> check)
    {
        var original = count.Text;
        // Whether two pictures of the count are the same, and if not, how much of it changed.
        (bool Same, string Detail) Compare(byte[] a, byte[] b)
        {
            var changed = 0; var most = 0;
            for (var i = 0; i < Math.Min(a.Length, b.Length); i += 4)
            {
                var delta = Math.Max(Math.Abs(a[i] - b[i]), Math.Max(Math.Abs(a[i + 1] - b[i + 1]), Math.Abs(a[i + 2] - b[i + 2])));
                if (delta > 0 || a[i + 3] != b[i + 3]) { changed++; most = Math.Max(most, delta); }
            }
            var same = a.Length == b.Length && changed == 0;
            return (same, changed == 0 ? "" : $" ({changed} pixels differ by up to {most} of 255{(a.Length != b.Length ? ", in boxes of different sizes" : "")})");
        }
        var scale = System.Windows.Media.VisualTreeHelper.GetDpi(count).PixelsPerDip;
        IEnumerable<System.Windows.Controls.TextBlock> Blocks(DependencyObject node) => Enumerable.Range(0, System.Windows.Media.VisualTreeHelper.GetChildrenCount(node))
            .Select(i => System.Windows.Media.VisualTreeHelper.GetChild(node, i)).SelectMany(child => child is System.Windows.Controls.TextBlock block ? [block] : Blocks(child));
        string Shown() => string.Concat(Blocks(count).Where(block => block.IsVisible).Select(block => block.Text));
        // Rendering an element directly draws it at its offset in the window, off a bitmap its own size, and a brush of it
        // stretches whatever it draws, including pieces rolling out above it. So the whole window is drawn and the count's box
        // cut out of it.
        byte[] Shot()
        {
            window.UpdateLayout();
            var root = (FrameworkElement)window.Content;
            var full = new System.Windows.Media.Imaging.RenderTargetBitmap((int)Math.Ceiling(root.ActualWidth * scale), (int)Math.Ceiling(root.ActualHeight * scale), 96 * scale, 96 * scale, System.Windows.Media.PixelFormats.Pbgra32);
            full.Render(root);
            var at = count.TranslatePoint(new Point(0, 0), root);
            var box = new Int32Rect((int)Math.Round(at.X * scale), (int)Math.Round(at.Y * scale), (int)Math.Ceiling(count.ActualWidth * scale), (int)Math.Ceiling(count.ActualHeight * scale));
            var pixels = new byte[box.Width * box.Height * 4]; full.CopyPixels(box, pixels, box.Width * 4, 0);
            check(pixels.Any(value => value != 0), "the count's picture for comparison is not blank");
            return pixels;
        }
        var flags = BindingFlags.NonPublic | BindingFlags.Instance;
        IEnumerable<IGrouping<DependencyObject, System.Windows.Controls.TextBlock>> Pieces() => Blocks(count).Where(block => block.IsVisible).GroupBy(block => System.Windows.Media.VisualTreeHelper.GetParent(block));
        double Shade() => ((UIElement)count.Child).Opacity;
        // Rolls to a new count, holds the pieces where the roll ends, and compares them with how they look once they settle.
        async Task<(int Rolling, int Still, bool Seamless, string Shown, string Detail)> Roll(string from, string to)
        {
            count.Text = from; await Task.Delay(900);
            // Until the clock first ticks, a roll that has just begun shows its starting point, which must be what was there.
            var before = Shot(); count.Text = to; var begun = Shot();
            var start = Compare(before, begun);
            check(start.Same, $"starting a roll from \"{from}\" to \"{to}\" redraws nothing until the digits move" + start.Detail);
            var pieces = Pieces().ToList();
            var rolling = pieces.Count(piece => piece.Count() > 1); var still = pieces.Count(piece => piece.Count() == 1);
            ((DispatcherTimer?)typeof(RollingText).GetField("settle", flags)!.GetValue(count))?.Stop();
            await Task.Delay(800); var ended = Shot();
            typeof(RollingText).GetMethod("Settle", flags)!.Invoke(count, null); var settled = Shot();
            var end = Compare(ended, settled);
            return (rolling, still, end.Same, Shown(), end.Detail);
        }
        if (SystemParameters.ClientAreaAnimation)
        {
            var roll = await Roll("218 items", "242 items");
            check(roll.Rolling == 2 && roll.Still == 2, $"the count rolls only the digits that change (218 to 242: {roll.Rolling} rolling, {roll.Still} still)");
            foreach (var (from, to) in new[] { ("218 items", "242 items"), ("242 items", "1 item"), ("9 items", "10 items") })
            {
                roll = await Roll(from, to);
                check(roll.Seamless && roll.Shown == to, $"rolling from \"{from}\" to \"{to}\" settles without a flicker or jump when the roll ends (shows \"{roll.Shown}\"){roll.Detail}");
            }
        }
        // Screen readers see a rolled count as one text named by its value, not the digits it rolled with.
        {
            count.Text = "218 items"; await Task.Delay(900); count.Text = "242 items"; await Task.Delay(900);
            var peer = System.Windows.Automation.Peers.UIElementAutomationPeer.CreatePeerForElement(count);
            check(peer.GetAutomationControlType() == System.Windows.Automation.Peers.AutomationControlType.Text && peer.GetName() == "242 items" && (peer.GetChildren()?.Count ?? 0) == 0,
                $"a rolled count reads as one text to screen readers (\"{peer.GetName()}\", {peer.GetChildren()?.Count ?? 0} parts)");
        }
        // While a new count is on its way the old one dims and stays, instead of a status flashing between the two.
        count.Text = "42 items"; await Task.Delay(900);
        count.ShowPending("Searching…"); await Task.Delay(400);
        check(count.Text == "42 items" && Shade() < 0.6, $"a pending count dims and keeps its number (shows \"{count.Text}\" at {Shade():0.##})");
        count.Text = "57 items"; await Task.Delay(900);
        check(Shade() == 1 && Shown() == "57 items", "the new count rolls in at full strength");
        // A search that finds as many titles as before brings the count back to full strength too.
        count.ShowPending("Searching…"); await Task.Delay(400); count.Text = "57 items"; await Task.Delay(400);
        check(Shade() == 1 && Shown() == "57 items", $"a count that comes back unchanged is no longer dimmed (at {Shade():0.##})");
        count.Text = "Loading library…"; count.ShowPending("Searching…");
        check(count.Text == "Searching…", "with no count yet, the status shows");
        count.Text = original;
    }

    // The checks that read drawn pixels run at each common display scaling, whatever this machine's display uses: CI runs at
    // 100% and the user's display at 150%, and each scaling rounds fractional sizes its own way. A toolbar baseline that was
    // right at 100% sat 2 px off at 150% while CI passed. SetRootDpi lays the window out and draws it as a display at that
    // scaling would. A real move between displays reaches the app as DpiChanged; this one calls what that handler calls.
    // The rolling count is checked only at the display's own scaling (CheckSearchLayout): it adds new text for every roll,
    // and elements added after SetRootDpi are not all laid out at the scaling set. One count showed rolled digits at
    // 38.667 and 52.667 (the 150% display's grid) beside new ones at 38 and 44 (100%'s), which no real display draws.
    private static async Task CheckScalings(MainWindow window, Action<bool, string> check)
    {
        var native = System.Windows.Media.VisualTreeHelper.GetDpi(window);
        var arrange = typeof(MainWindow).GetMethod("ArrangeLibraryToolbar", BindingFlags.NonPublic | BindingFlags.Instance)!;
        try
        {
            // The toolbar check counts "218 items". Rolled to before any scaling is set, its digits are redrawn at each
            // scaling like the rest of the window; rolled to after, they would keep the display's own grid.
            // The checks at each scaling refresh the library, which sets its own count, and a refresh from an earlier check can
            // land after this one sets it. Before each scaling, the count goes back to "218 items" at the display's own scaling
            // and is set until it holds; set after the scaling changes, it would roll on the display's grid (2 px off at 200%).
            var count = (RollingText)window.FindName("ResultCount"); var first = true;
            async Task HoldCount()
            {
                if (!first && count.Text == "218 items" && !count.Pending) return;
                first = false;
                Rescale(window, native.DpiScaleX); arrange.Invoke(window, null); await Task.Delay(300);
                for (var attempt = 0; attempt < 10 && (attempt == 0 || count.Text != "218 items" || count.Pending); attempt++) { count.Text = "218 items"; await Task.Delay(900); }
            }
            foreach (var scale in new[] { 1.0, 1.25, 1.5, 1.75 })
            {
                var at = $" (at {scale * 100:0}% scaling)";
                void Scaled(bool condition, string message) => check(condition, message + at);
                await HoldCount();
                Rescale(window, scale); arrange.Invoke(window, null); await Task.Delay(300); window.UpdateLayout();
                check(Math.Abs(System.Windows.Media.VisualTreeHelper.GetDpi((FrameworkElement)window.FindName("LibraryToolbar")).DpiScaleY - scale) < 0.001,
                    "the window lays out and draws at the scaling set" + at);
                await CheckToolbarBaseline(window, Scaled);
                await CheckThreadHang(window, Scaled);
                await CheckPageTitleBaseline(window, Scaled);
                await CheckCollapsedRail(window, Scaled);
                Scaled(PebbleShadowWhole(scale), "a pebble's shadow is drawn whole, not cut off at the button's edges");
            }
        }
        finally { Rescale(window, native.DpiScaleX); arrange.Invoke(window, null); await Task.Delay(300); }
    }
    // SetRootDpi changes the scaling, but text already laid out keeps the shapes it had at the old one until something
    // measures it again, so every element is measured and drawn afresh, as in a window opened at that scaling.
    private static void Rescale(MainWindow window, double scale)
    {
        System.Windows.Media.VisualTreeHelper.SetRootDpi(window, new DpiScale(scale, scale));
        void Refresh(DependencyObject node)
        {
            if (node is UIElement element) { element.InvalidateMeasure(); element.InvalidateVisual(); }
            for (var i = 0; i < System.Windows.Media.VisualTreeHelper.GetChildrenCount(node); i++) Refresh(System.Windows.Media.VisualTreeHelper.GetChild(node, i));
        }
        Refresh(window);
    }

    // The words, the count and the buttons share one baseline, measured as where the ink of letters without descenders ends.
    private static async Task CheckToolbarBaseline(MainWindow window, Action<bool, string> check)
    {
        var toolbar = (FrameworkElement)window.FindName("LibraryToolbar");
        var count = (FrameworkElement)window.FindName("ResultCount");
        var scan = (System.Windows.Controls.Button)window.FindName("RescanButton");
        ((RollingText)count).Text = "218 items"; await Task.Delay(900);
        var scale = System.Windows.Media.VisualTreeHelper.GetDpi(toolbar).PixelsPerDip;
        var root = (FrameworkElement)window.Content; window.UpdateLayout();
        var full = new System.Windows.Media.Imaging.RenderTargetBitmap((int)Math.Ceiling(root.ActualWidth * scale), (int)Math.Ceiling(root.ActualHeight * scale), 96 * scale, 96 * scale, System.Windows.Media.PixelFormats.Pbgra32);
        full.Render(root);
        var stride = full.PixelWidth * 4; var pixels = new byte[stride * full.PixelHeight]; full.CopyPixels(pixels, stride, 0);
        // The last row where the element's right-hand part (from `from`, a fraction of its width) has ink unlike the canvas.
        int InkBottom(FrameworkElement element, double from)
        {
            var at = element.TranslatePoint(new Point(0, 0), root);
            int x0 = (int)((at.X + element.ActualWidth * from) * scale), x1 = (int)((at.X + element.ActualWidth) * scale) - 1;
            int y0 = (int)(at.Y * scale), y1 = (int)((at.Y + element.ActualHeight) * scale) - 1;
            var ground = pixels.AsSpan((y0 * stride) + (x0 * 4), 4).ToArray(); var last = -1;
            for (var y = y0; y <= y1; y++) for (var x = x0; x <= x1; x++)
            {
                var i = y * stride + x * 4;
                if (Math.Abs(pixels[i] - ground[0]) + Math.Abs(pixels[i + 1] - ground[1]) + Math.Abs(pixels[i + 2] - ground[2]) > 90) { last = y; break; }
            }
            return last;
        }
        // "items" is the right part of the count; "218" has no descending figures either. The word is read from its text, as
        // the thread hangs at the foot of its button.
        int lineWord = InkBottom(TextOf((FrameworkElement)window.FindName("AnimeLibraryNav")), 0), lineCount = InkBottom(count, 0.55), lineScan = InkBottom(scan, 0);
        check(Math.Abs(lineCount - lineWord) <= 1 && Math.Abs(lineScan - lineWord) <= 1,
            $"the categories, the count and the buttons share one baseline (words {lineWord}, count {lineCount}, Rescan {lineScan} at {scale:0.##}x)");
    }

    private static FrameworkElement TextOf(FrameworkElement element)
    {
        for (var i = 0; i < System.Windows.Media.VisualTreeHelper.GetChildrenCount(element); i++)
        {
            var child = System.Windows.Media.VisualTreeHelper.GetChild(element, i);
            if (child is System.Windows.Controls.TextBlock text) return text;
            if (child is FrameworkElement nested && TextOf(nested) is System.Windows.Controls.TextBlock found) return found;
        }
        return element;
    }

    // A thread selector's light hangs just under its words, clear of their descenders: its bright line is drawn between 0.45 and
    // 0.7 of the words' size under their baseline. It once ran on a thread halfway through the room under the words' boxes,
    // about 0.9 of their size down, and looked detached from them.
    private static async Task CheckThreadHang(MainWindow window, Action<bool, string> check)
    {
        var bar = (ThreadBar)window.FindName("LibraryCategoryBar");
        var word = (FrameworkElement)window.FindName("AnimeLibraryNav"); var text = (System.Windows.Controls.TextBlock)TextOf(word);
        var chosen = ((System.Windows.Controls.Panel)bar.Content).Children.OfType<FrameworkElement>().FirstOrDefault(ThreadBar.IsChosen);
        await Dispatcher.Yield(DispatcherPriority.ApplicationIdle); window.UpdateLayout();
        var scale = System.Windows.Media.VisualTreeHelper.GetDpi(word).PixelsPerDip; var root = (FrameworkElement)window.Content;
        var full = new System.Windows.Media.Imaging.RenderTargetBitmap((int)Math.Ceiling(root.ActualWidth * scale), (int)Math.Ceiling(root.ActualHeight * scale), 96 * scale, 96 * scale, System.Windows.Media.PixelFormats.Pbgra32);
        full.Render(root);
        var stride = full.PixelWidth * 4; var pixels = new byte[stride * full.PixelHeight]; full.CopyPixels(pixels, stride, 0);
        var at = text.TranslatePoint(new Point(0, 0), root); var below = bar.TranslatePoint(new Point(0, bar.ActualHeight), root).Y;
        int x0 = (int)(at.X * scale), x1 = (int)((at.X + text.ActualWidth) * scale) - 1, y0 = (int)(at.Y * scale), y1 = (int)(below * scale) - 1;
        var ground = pixels.AsSpan(y0 * stride + x0 * 4, 4).ToArray();
        int Contrast(int x, int y) { var i = y * stride + x * 4; return Math.Abs(pixels[i] - ground[0]) + Math.Abs(pixels[i + 1] - ground[1]) + Math.Abs(pixels[i + 2] - ground[2]); }
        // "Anime" is not chosen and has no descenders, so its ink ends at the row's baseline, which the chosen word shares.
        var baseline = -1;
        for (var y = y0; y <= y1 && baseline < 0; y++) if (Enumerable.Range(x0, x1 - x0 + 1).Any(x => Contrast(x, y) > 60)) baseline = y;
        for (var y = baseline; baseline >= 0 && y <= y1; y++) if (Enumerable.Range(x0, x1 - x0 + 1).Any(x => Contrast(x, y) > 60)) baseline = y; else break;
        // The light's bright line is the row that stands out most under the middle of the chosen word.
        var middle = chosen is null ? -1 : (int)((chosen.TranslatePoint(new Point(0, 0), root).X + (chosen.ActualWidth - ((System.Windows.Controls.Control)chosen).Padding.Right) / 2) * scale);
        var line = -1; var strongest = 15;
        for (var y = baseline + 1; baseline >= 0 && middle >= 0 && y <= y1; y++) { var contrast = Enumerable.Range(middle - 2, 4).Sum(x => Contrast(x, y)) / 4; if (contrast > strongest) (line, strongest) = (y, contrast); }
        var hang = (line - baseline - 1) / scale / text.FontSize;
        check(baseline >= 0 && line >= 0 && hang >= 0.45 && hang <= 0.7,
            $"a thread selector's light hangs just under its words (gap {hang:0.##} of the words' size: baseline at row {baseline}, light at {line}, contrast {strongest})");
    }

    // Every page but the player and the welcome page is named in the caption row, as its sidebar entry is, and starts under it.
    private static async Task CheckPageTitles(MainWindow window, Action<bool, string> check)
    {
        object? Call(string name, params object?[] arguments) => typeof(MainWindow).GetMethods(BindingFlags.NonPublic | BindingFlags.Instance)
            .First(method => method.Name == name && method.GetParameters().Length == arguments.Length).Invoke(window, arguments);
        var title = (System.Windows.Controls.TextBlock)window.FindName("PageTitle");
        var content = (FrameworkElement)window.FindName("ContentArea");
        var root = (FrameworkElement)window.Content;
        var heading = (Style)window.FindResource("PageHeading");
        var items = (List<MediaItem>)typeof(MainWindow).GetField("items", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!;
        var pages = new (string Name, Action Open, string Expected)[]
        {
            ("Home", () => Call("ShowPage", "Home"), "Home"),
            ("Search", () => Call("OpenSearch", false), "Search"),
            ("Library", () => Call("NavigateLibrary", 0, null, null, null), "Library"),
            ("Music", () => Call("NavigateLibrary", LibraryCatalog.Music, null, null, null), "Music"),
            ("Details", () => Call("Select", items.First(item => !item.IsMusic && !item.IsExtra)), "Library"),
            ("Queues", () => Call("ShowPage", "Queues"), "Queues"),
            ("Watch rooms", () => Call("ShowPage", "Rooms"), "Watch rooms"),
            ("Settings", () => Call("ShowPage", "Settings"), "Settings"),
        };
        static IEnumerable<DependencyObject> Tree(DependencyObject node)
        {
            yield return node;
            for (var i = 0; i < System.Windows.Media.VisualTreeHelper.GetChildrenCount(node); i++)
                foreach (var child in Tree(System.Windows.Media.VisualTreeHelper.GetChild(node, i))) yield return child;
        }
        foreach (var (name, open, expected) in pages)
        {
            open(); await Task.Delay(100); window.UpdateLayout();
            var top = title.TranslatePoint(new Point(0, 0), root).Y; var start = content.TranslatePoint(new Point(0, 0), root).Y;
            check(title.IsVisible && title.Text == expected, $"{name} is titled \"{expected}\" (shows \"{(title.IsVisible ? title.Text : "nothing")}\")");
            check(top < 40 && top + title.ActualHeight <= start + 0.5,
                $"{name}'s title sits in the caption row and its page starts under it (title {top:0.#} to {top + title.ActualHeight:0.#}, page from {start:0.#})");
            // The page itself no longer repeats the name in a heading of its own.
            var repeated = Tree(content).OfType<System.Windows.Controls.TextBlock>().Where(text => text.Style == heading && text.IsVisible).Select(text => text.Text).ToList();
            check(repeated.Count == 0, $"{name} has no second page heading ({string.Join(", ", repeated)})");
        }
        // A guest's Queues page names the host whose queues it edits; that is checked with the host's queues (GuestLibraryLayoutChecks).
        // The player covers the window and has no caption row, so it has no title.
        Call("ShowPage", "Room"); await Task.Delay(100); window.UpdateLayout();
        check(!title.IsVisible, "the player has no page title");
        Call("NavigateLibrary", 0, null, null, null); await Task.Delay(100);
        check(title.IsVisible && !title.IsHitTestVisible, "the title lets clicks through to the caption, which drags the window");
    }

    // The title stands on the line of the sidebar's name, in layout and as drawn, to within a pixel.
    // In layout, each baseline is the text's top, rounded to whole pixels, plus its font's baseline. The title's top is 8 DIP;
    // the name's is centred in the sidebar's header. At 100%, 125%, 150% and 175% the title's baseline lies 0.3, 0.87 above,
    // 0.55 below and 0.02 above the name's (in pixels): a top that moves in whole pixels cannot close a gap under one.
    // As drawn, where the ink of their first letters (neither with a descender) ends can differ by a row, and not always the
    // same way: Display text snaps each size's glyphs to pixels on its own. At 150%, with the title's top at 12 px and the
    // name's at 26 px in both runs, the title's ink ended on the name's row (53) in a window opened at 150%, as on a 150%
    // display, and on row 54 in one opened at 100% and set to 150%, as on CI and in a window dragged between displays (at 175%,
    // likewise: 62 and 63). A top a pixel higher only swaps which run is off. At 125% the title's ink ends a row above the name's in both runs. The title
    // keeps the top that puts it on the name's row on a display opened at 150%, the user's.
    private static async Task CheckPageTitleBaseline(MainWindow window, Action<bool, string> check)
    {
        typeof(MainWindow).GetMethod("NavigateLibrary", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, [0, null, null, null]);
        await Task.Delay(100);
        var title = (FrameworkElement)window.FindName("PageTitle"); var brand = (FrameworkElement)window.FindName("RailBrandName");
        var scale = System.Windows.Media.VisualTreeHelper.GetDpi(title).PixelsPerDip;
        var root = (FrameworkElement)window.Content; window.UpdateLayout();
        var full = new System.Windows.Media.Imaging.RenderTargetBitmap((int)Math.Ceiling(root.ActualWidth * scale), (int)Math.Ceiling(root.ActualHeight * scale), 96 * scale, 96 * scale, System.Windows.Media.PixelFormats.Pbgra32);
        full.Render(root);
        var stride = full.PixelWidth * 4; var pixels = new byte[stride * full.PixelHeight]; full.CopyPixels(pixels, stride, 0);
        // The last row with ink, unlike the ground at the element's corner, in the element's first `to` (a fraction of its width).
        int InkBottom(FrameworkElement element, double to)
        {
            var at = element.TranslatePoint(new Point(0, 0), root);
            int x0 = (int)(at.X * scale), x1 = (int)((at.X + element.ActualWidth * to) * scale);
            int y0 = (int)(at.Y * scale), y1 = Math.Min(full.PixelHeight, (int)((at.Y + element.ActualHeight) * scale)) - 1;
            var ground = pixels.AsSpan((y0 * stride) + (x0 * 4), 4).ToArray(); var last = -1;
            for (var y = y0; y <= y1; y++) for (var x = x0; x <= x1; x++)
            {
                var i = y * stride + x * 4;
                if (Math.Abs(pixels[i] - ground[0]) + Math.Abs(pixels[i + 1] - ground[1]) + Math.Abs(pixels[i + 2] - ground[2]) > 90) { last = y; break; }
            }
            return last;
        }
        // "L" of Library and "B" of BlackPearl.
        int line = InkBottom(title, 0.12), name = InkBottom(brand, 0.08);
        // The baseline in device pixels: the text's top as laid out, plus its font's baseline at its size.
        double Baseline(System.Windows.Controls.TextBlock text) =>
            (text.TranslatePoint(new Point(0, 0), root).Y + text.FontFamily.Baseline * text.FontSize) * scale;
        double titleBase = Baseline((System.Windows.Controls.TextBlock)title), nameBase = Baseline((System.Windows.Controls.TextBlock)brand);
        check(Math.Abs(titleBase - nameBase) < 1,
            $"the page title's baseline is laid out on the sidebar name's (title {titleBase:0.##} px, name {nameBase:0.##} px at {scale:0.##}x)");
        check(line > 0 && name > 0 && Math.Abs(line - name) <= 1, $"the page title is drawn on the line of the sidebar's name (title ink ends on row {line}, name's on {name} at {scale:0.##}x)");
    }

    // Categories show their location and actions in one toolbar row; Search shows its field and filters there instead.
    private static async Task CheckSearchLayout(MainWindow window, Action<bool, string> check)
    {
        void Call(string name, params object?[] arguments) => typeof(MainWindow).GetMethod(name, BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, arguments);
        var search = (System.Windows.Controls.TextBox)window.FindName("SearchBox");
        var scan = (System.Windows.Controls.Button)window.FindName("RescanButton");
        var status = (System.Windows.Controls.ComboBox)window.FindName("LibraryStatusFilter");
        var frame = (FrameworkElement)window.FindName("SearchFrame");
        var header = (FrameworkElement)window.FindName("SearchHeader");
        var crumbs = (FrameworkElement)window.FindName("LibraryBreadcrumbs");
        var toolbar = (FrameworkElement)window.FindName("LibraryToolbar");
        var grid = (FrameworkElement)window.FindName("PosterGrid");
        var content = (FrameworkElement)window.FindName("ContentArea");
        Call("NavigateLibrary", 0, null, null, null); await Task.Delay(100); window.UpdateLayout();
        check(header.Visibility == Visibility.Collapsed && crumbs.Visibility == Visibility.Visible && scan.Visibility == Visibility.Visible,
            "library categories show their location and actions rather than a search field");
        var height = toolbar.ActualHeight;
        check(height >= 40 && scan.ActualHeight <= height, "the library toolbar keeps one usable height for its location and actions");
        var original = scan.Content; scan.Content = "Cancel scan"; window.UpdateLayout();
        check(toolbar.ActualHeight == height, "scan button label changes keep the toolbar height");
        scan.Content = original; window.UpdateLayout();
        // The categories share their row with the count and actions, and a narrow window moves the actions under them rather than overlapping.
        var categories = (FrameworkElement)window.FindName("LibraryCategoryBar");
        // The actions line up with the category words; the thread runs under them.
        var words = (FrameworkElement)window.FindName("AllLibraryNav");
        var add = (FrameworkElement)window.FindName("AddTitleButton");
        var count = (FrameworkElement)window.FindName("ResultCount");
        Rect Box(FrameworkElement element) => new(element.TranslatePoint(new Point(0, 0), toolbar), new Size(element.ActualWidth, element.ActualHeight));
        string Crowded()
        {
            var parts = new[] { categories, count, scan, add }.Where(element => element.IsVisible).ToList();
            var problems = parts.SelectMany((a, i) => parts.Skip(i + 1).Where(b => Rect.Intersect(Box(a), Box(b)) is { IsEmpty: false, Width: > 0.5, Height: > 0.5 }).Select(b => $"{a.Name} overlaps {b.Name}"))
                .Concat(parts.Where(element => Box(element).Right > toolbar.ActualWidth + 0.5).Select(element => $"{element.Name} runs past the toolbar"))
                // A bar given less room than its segments need shrinks to that room and cuts its last segments off.
                .Concat(SegmentsEnd() > categories.ActualWidth + 0.5 ? [$"the categories are cut off (segments end at {SegmentsEnd():0.#} in a bar {categories.ActualWidth:0.#} wide)"] : Array.Empty<string>());
            return string.Join("; ", problems);
        }
        double SegmentsEnd()
        {
            var last = ((System.Windows.Controls.Panel)window.FindName("LibraryCategories")).Children.OfType<FrameworkElement>().LastOrDefault(segment => segment.IsVisible);
            return !categories.IsVisible || last is null ? 0 : last.TranslatePoint(new Point(last.ActualWidth, 0), categories).X;
        }
        // Box middles agree to within the nudges that put the text on one baseline, which is checked exactly further on.
        double Middle(FrameworkElement element) => Box(element).Top + element.ActualHeight / 2;
        check(categories.IsVisible && Math.Abs(Middle(words) - Middle(scan)) < 1.5 && Crowded() == "",
            $"the library's categories, count and actions share one row ({Box(categories)}, {Box(scan)}{(Crowded() is { Length: > 0 } c ? "; " + c : "")})");
        var wide = window.Width; window.Width = window.MinWidth; await Task.Delay(150); window.UpdateLayout();
        check(Crowded() == "" && (Math.Abs(Middle(words) - Middle(scan)) < 1.5 || Box(scan).Top >= Box(categories).Bottom),
            $"a narrow window keeps the categories and actions apart ({toolbar.ActualWidth:0} wide{(Crowded() is { Length: > 0 } n ? ": " + n : "")})");
        // Too narrow for the categories and actions side by side: the actions take a row of their own and the categories keep their whole width.
        toolbar.Width = SegmentsEnd() + 140; await Task.Delay(150); window.UpdateLayout();
        check(Crowded() == "" && Box(scan).Top >= Box(categories).Bottom,
            $"a toolbar too narrow for one row puts the actions under the categories, uncut ({toolbar.ActualWidth:0} wide{(Crowded() is { Length: > 0 } w ? ": " + w : "")})");
        // A little short of room: Add title shortens to its plus and everything stays on one row.
        var addWidths = ((double Full, double Compact))typeof(MainWindow).GetField("addTitleWidths", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!;
        check(addWidths.Compact < addWidths.Full - 30, $"Add title is much narrower as only its plus ({addWidths.Compact:0.#} against {addWidths.Full:0.#})");
        toolbar.Width = SegmentsEnd() + 16 + count.DesiredSize.Width + scan.DesiredSize.Width + addWidths.Compact + 2; await Task.Delay(150); window.UpdateLayout();
        check(Crowded() == "" && Math.Abs(Middle(words) - Middle(scan)) < 1.5 && ((System.Windows.Controls.Button)add).Content is not string,
            $"a toolbar a little short of room shortens Add title to its plus and keeps one row ({toolbar.ActualWidth:0} wide{(Crowded() is { Length: > 0 } s ? ": " + s : "")})");
        toolbar.Width = double.NaN;
        window.Width = wide; await Task.Delay(150); window.UpdateLayout();
        check(Math.Abs(Middle(words) - Middle(scan)) < 1.5 && toolbar.ActualHeight == height, "widening the window brings the actions back beside the categories");
        await CheckRollingCount(window, (RollingText)count, check);
        await CheckToolbarBaseline(window, check);
        Call("OpenSearch", false); await Task.Delay(100); window.UpdateLayout();
        check(header.Visibility == Visibility.Visible && crumbs.Visibility == Visibility.Collapsed && scan.Visibility == Visibility.Collapsed,
            "Search shows its field and filters in place of the category's location and actions");
        check(System.Windows.Automation.AutomationProperties.GetItemStatus((DependencyObject)window.FindName("SearchNav")) == "Selected" &&
            System.Windows.Automation.AutomationProperties.GetItemStatus((DependencyObject)window.FindName("LibraryNav")) == "" &&
            System.Windows.Automation.AutomationProperties.GetItemStatus((DependencyObject)window.FindName("AllLibraryNav")) == "",
            "the sidebar marks Search, and no library category, as current");
        var location = grid.TranslatePoint(new Point(0, 0), content);
        var width = frame.ActualWidth;
        search.Focus(); await Dispatcher.Yield(DispatcherPriority.Input); window.UpdateLayout();
        check(grid.TranslatePoint(new Point(0, 0), content) == location, "focusing search does not move the poster grid");
        search.Text = "Movie"; await Task.Delay(300); window.UpdateLayout();
        check(frame.ActualWidth == width && grid.TranslatePoint(new Point(0, 0), content) == location, "search text and clear button do not resize the field or move the grid");
        search.Clear(); await Task.Delay(300);
        var scroll = (System.Windows.Controls.ScrollViewer)window.FindName("LibraryScroll");
        // The slim scroll bar sits in the page's margin beside the grid, so showing it never changes the grid's width.
        var presenter = (FrameworkElement)scroll.Template.FindName("PART_ScrollContentPresenter", scroll);
        var bar = (FrameworkElement)scroll.Template.FindName("PART_VerticalScrollBar", scroll);
        var shown = scroll.VerticalScrollBarVisibility;
        scroll.VerticalScrollBarVisibility = System.Windows.Controls.ScrollBarVisibility.Hidden; window.UpdateLayout(); var hiddenWidth = presenter.ActualWidth;
        scroll.VerticalScrollBarVisibility = System.Windows.Controls.ScrollBarVisibility.Visible; window.UpdateLayout(); var visibleWidth = presenter.ActualWidth;
        var barLeft = bar.TranslatePoint(new Point(0, 0), grid).X;
        scroll.VerticalScrollBarVisibility = shown; window.UpdateLayout();
        check(shown == System.Windows.Controls.ScrollBarVisibility.Auto && hiddenWidth == visibleWidth && barLeft >= grid.ActualWidth && bar.ActualWidth <= 10,
            $"the poster grid has a slim scroll bar beside it that never changes its width (grid {grid.ActualWidth:0}, bar at {barLeft:0}, content {hiddenWidth:0} / {visibleWidth:0})");
        var menus = new[] { "SearchAudio", "SearchSubtitles", "SearchGenre", "SearchDecade", "SearchLengthFilter", "SearchRating", "LibraryStatusFilter" }
            .Select(name => (System.Windows.Controls.ComboBox)window.FindName(name)).ToArray();
        check(frame.ActualHeight >= 40 && menus.All(menu => menu.ActualHeight == status.ActualHeight && menu.ActualHeight >= 32),
            "filter menus share one usable height under a full-height search field");
        check(menus[0].Items.Count >= 1 && ((SearchChoice)menus[0].Items[0]).Code == "" && menus[1].Items.OfType<SearchChoice>().Any(x => x.Code == LibrarySearchFilters.NoSubtitles),
            "language menus start with Any, and subtitles offer No subtitles");
        // An open menu takes the next click to close itself; a click on another pill or type of title still acts.
        var length = menus[4]; var rating = menus[5];
        var kinds = ((System.Windows.Controls.Panel)window.FindName("SearchKinds")).Children.OfType<System.Windows.Controls.RadioButton>().ToArray();
        Point Center(FrameworkElement element) => element.TranslatePoint(new Point(element.ActualWidth / 2, element.ActualHeight / 2), header);
        length.IsDropDownOpen = true;
        Call("ClickThrough", length, Center(rating)); await Task.Delay(100);
        check(rating.IsDropDownOpen, "clicking another filter while a menu is open opens that filter");
        rating.IsDropDownOpen = false; length.IsDropDownOpen = true;
        Call("ClickThrough", length, Center(kinds[1])); await Task.Delay(100);
        check(kinds[1].IsChecked == true, "clicking a type of title while a menu is open picks it");
        length.IsDropDownOpen = false; kinds[0].IsChecked = true;
        rating.SelectedIndex = 2; window.UpdateLayout();
        var clear = LibraryScrollingChecks.Descendants(rating).OfType<System.Windows.Controls.Button>().Single(button => button.Command is not null);
        length.IsDropDownOpen = true;
        Call("ClickThrough", length, Center(clear)); await Task.Delay(100);
        check(rating.SelectedIndex == 0 && !rating.IsDropDownOpen, "clicking a filter's clear button while another menu is open clears it");
        length.IsDropDownOpen = false; await Task.Delay(400);
        // A filter menu grows out of its pill like the player's menus, and folds back into it before it closes.
        var popup = (PlayerMenuPopup)status.Template.FindName("PART_Popup", status);
        void Snapshot(string name)
        {
            if (popup.Child is not FrameworkElement child || child.ActualWidth < 1) return;
            var image = new System.Windows.Media.Imaging.RenderTargetBitmap((int)child.ActualWidth, (int)child.ActualHeight, 96, 96, System.Windows.Media.PixelFormats.Pbgra32);
            image.Render(child);
            var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder(); encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(image));
            Directory.CreateDirectory("artifacts/ui-review/screens");
            using var output = File.Create($"artifacts/ui-review/screens/{name}.png"); encoder.Save(output);
        }
        status.IsDropDownOpen = true; await Task.Delay(120); Snapshot("filter-menu-growing");
        await Task.Delay(600); Snapshot("filter-menu-open");
        check(popup.IsOpen && popup.Child?.Clip is null, "a filter menu opens fully, with nothing left clipping it");
        status.IsDropDownOpen = false;
        var folding = popup.IsOpen;
        await Task.Delay(500);
        check(!popup.IsOpen && (folding || !SystemParameters.ClientAreaAnimation), "a filter menu folds back into its pill before it closes");
        status.Focus(); window.UpdateLayout();
    }

    private static async Task CheckBackNavigation(MainWindow window, Action<bool, string> check)
    {
        const BindingFlags flags = BindingFlags.NonPublic | BindingFlags.Instance | BindingFlags.Static;
        object? Call(string name, params object[] values) => typeof(MainWindow).GetMethod(name, flags)!.Invoke(window, values);
        object? Field(string name) => typeof(MainWindow).GetField(name, flags)!.GetValue(window);
        var search = (System.Windows.Controls.TextBox)window.FindName("SearchBox");
        var filter = (System.Windows.Controls.ComboBox)window.FindName("LibraryStatusFilter");
        var anime = ((System.Windows.Controls.Panel)window.FindName("SearchKinds")).Children.OfType<System.Windows.Controls.RadioButton>().Single(x => (string)x.Tag == "3");
        bool Searching() => (bool)Field("librarySearch")!;
        Call("OpenSearch", false); search.Text = "Navigation"; filter.SelectedIndex = 1; anime.IsChecked = true;
        Call("NavigateLibrary", 4, null!, null!, null!);
        check(!Searching() && (int)Field("libraryCategory")! == 4, "a library category leaves Search");
        Call("BrowseHistory", true);
        check(Searching() && search.Text == "Navigation" && filter.SelectedIndex == 1 && anime.IsChecked == true, "Back from a category returns to Search with its text and filters");
        Call("BrowseHistory", false);
        check(!Searching() && (int)Field("libraryCategory")! == 4, "Forward returns to the category");
        Call("BrowseHistory", true);
        Call("ShowPage", "Settings");
        Call("BrowseHistory", true); await Task.Delay(150);
        check(Field("currentPage") as string == "Library" && Searching() && search.Text == "Navigation" && filter.SelectedIndex == 1, "back restores Search, its text and its filters");
        Call("BrowseHistory", false);
        check(Field("currentPage") as string == "Settings", "forward restores the page left by Back");
        Call("BrowseHistory", true); Call("ShowPage", "Queues");
        check(!(bool)Call("BrowseHistory", false)!, "a new navigation clears forward history");
        var mouse = new System.Windows.Input.MouseButtonEventArgs(System.Windows.Input.Mouse.PrimaryDevice, Environment.TickCount, System.Windows.Input.MouseButton.XButton1) { RoutedEvent = System.Windows.Input.Mouse.PreviewMouseUpEvent };
        Call("NavigationMouseUp", window, mouse);
        check(mouse.Handled && Field("currentPage") as string == "Library", "mouse back button uses the same browsing history");
        var media = ((IEnumerable<MediaItem>)Field("items")!).First(x => x.Series is not null);
        Call("NavigateLibrary", 2, LibraryIdentity.ShowKey(media), media.Kind, 1);
        Call("Select", media); Call("BrowseHistory", true);
        check(Field("currentPage") as string == "Library" && (int?)Field("browseSeason") == 1, "Back from an episode returns to its previous season view");
        check((bool)Call("GestureControl", search)!, "swipe navigation ignores text entry controls");
        Call("ShowPage", "Settings");
        var hook = typeof(MainWindow).GetMethod("NavigationWindowMessage", flags)!;
        void Horizontal(int delta)
        {
            hook.Invoke(window, new object[] { IntPtr.Zero, 0x020e, new IntPtr((long)(ushort)(short)delta << 16), IntPtr.Zero, false });
        }
        Horizontal(-120); Horizontal(-120);
        check(Field("currentPage") as string == "Settings", "small horizontal movements do not accidentally navigate");
        Horizontal(-120); Horizontal(-360);
        check(Field("currentPage") as string == "Library", "horizontal swipe goes Back once and ignores its inertia");
        Call("OpenSearch", false); Call("ShowPage", "Home"); Call("LibraryNavClick", window, new RoutedEventArgs());
        check(Field("currentPage") as string == "Library" && !Searching() &&
            System.Windows.Automation.AutomationProperties.GetItemStatus((DependencyObject)window.FindName("LibraryNav")) == "Selected",
            "the Library entry opens the library, not Search, after Search was used from another page");
        Call("ShowPage", "Home"); Call("OpenSearch", false); Call("BrowseHistory", true);
        check(Field("currentPage") as string == "Home" && !Searching(), "Back from Search to Home leaves Search behind");
        // An episode opened from Search, then left without Back (closing the player shows the library), must not leave
        // Search holding the episode's season: Search then showed Season details and Auto-download for that show.
        Call("OpenSearch", false); Call("Select", media); Call("ShowPage", "Library"); await Task.Delay(150);
        check(!Searching() && ((UIElement)window.FindName("SearchHeader")).Visibility != Visibility.Visible,
            "a title opened from Search leaves Search, so the library shows its season rather than Search with season details");
        Call("OpenSearch", false); await Task.Delay(150);
        check(Searching() && ((UIElement)window.FindName("SeasonInformation")).Visibility != Visibility.Visible &&
            ((UIElement)window.FindName("FollowShowButton")).Visibility != Visibility.Visible,
            "Search shows no season details or show actions after a title was opened from it");
        Call("NavigateLibrary", 0, null!, null!, null!);
    }

    private static void CheckQueueEditing(MainWindow window, LibraryStore store, Action<bool, string> check)
    {
        const BindingFlags flags = BindingFlags.NonPublic | BindingFlags.Instance;
        object Field(string name) => typeof(MainWindow).GetField(name, flags)!.GetValue(window)!;
        void Set(string name, object value) => typeof(MainWindow).GetField(name, flags)!.SetValue(window, value);
        void Call(string name, params object[] values) => typeof(MainWindow).GetMethod(name, flags)!.Invoke(window, values);
        var saved = (List<SavedQueue>)Field("savedQueues");
        var media = ((IEnumerable<MediaItem>)Field("items")).Take(2).ToArray();
        var fixture = new SavedQueue("queue-edit-fixture", "Test queue", [media[0].Id, "missing-media", media[0].Id, media[1].Id]);
        saved.Add(fixture); Call("SelectPlaybackQueue", fixture); Call("OpenQueue", fixture.Id); Set("queuePosition", 1);
        var list = (System.Windows.Controls.ListBox)window.FindName("SavedQueueItems");
        check(list.Items.Count == 4, "queue cards retain missing entries and duplicate occurrences");
        Call("MoveSavedEntry", fixture, 2, 0);
        var reordered = saved.Single(x => x.Id == fixture.Id);
        check(reordered.MediaIds.SequenceEqual([media[0].Id, media[0].Id, "missing-media", media[1].Id]), "drag reorder moves one duplicate occurrence to the requested position");
        check((int)Field("queuePosition") == 0, "reordering keeps the exact playing duplicate as the active entry");
        Call("ApplyQueueOrder", fixture, new[] { 0 });
        check(saved.Single(x => x.Id == fixture.Id).MediaIds.Length == 4, "stale queue edits cannot overwrite newer ordering");
        var button = new System.Windows.Controls.Button { Tag = list.Items[2] };
        Call("RemoveSavedItem", button, new RoutedEventArgs());
        var afterRemoval = saved.Single(x => x.Id == fixture.Id);
        check(afterRemoval.MediaIds.SequenceEqual([media[0].Id, media[0].Id, media[1].Id]), "card remove targets a missing entry without removing another video");
        check((int)Field("queuePosition") == 0, "removing another card preserves the playback position");
        button.Tag = list.Items[0]; Call("RemoveSavedItem", button, new RoutedEventArgs());
        check((int)Field("queuePosition") == -1, "removing the current entry leaves the following duplicate next to play");
        var persisted = Wire.Read<SavedQueue[]>(store.Setting("queues")!).Single(x => x.Id == fixture.Id);
        check(persisted.MediaIds.SequenceEqual([media[0].Id, media[1].Id]), "queue reordering and per-card deletion persist immediately");
        Call("ShowPage", "Queues"); window.UpdateLayout();
        check(list.ActualHeight > 100 && list.AllowDrop, "redesigned queue keeps a usable drag-and-drop list");
        Call("ShowAllQueues");
        check(((FrameworkElement)window.FindName("QueueGalleryView")).Visibility == Visibility.Visible, "the queue page returns to the gallery of queues");
        Call("BrowseHistory", true);
        check(Field("openQueueId") as string == fixture.Id && ((FrameworkElement)window.FindName("QueueDetailView")).Visibility == Visibility.Visible,
            "Back from the gallery reopens the queue that was open");
        var picker = (System.Windows.Controls.ComboBox)window.FindName("PlayerQueuePicker");
        check(picker.Items.Cast<SavedQueue>().All(item => item.Name != "No queue"), "the player queue picker lists only queues; the switch turns the queue off");
        Call("QueueModeOffClicked", window, new RoutedEventArgs());
        check(((List<MediaItem>)Field("queue")).Count == 0 && (int)Field("queuePosition") == -1,
            "No queue disables active queue playback and clears its cursor");
        check(saved.Single(item => item.Id == fixture.Id).MediaIds.SequenceEqual([media[0].Id, media[1].Id]),
            "No queue preserves saved queue contents");
        check(store.Setting("activeQueue") == "" && Wire.Read<string[]>(store.Setting("queue")!).Length == 0,
            "No queue persists independently of saved queues");
        var lastQueue = store.Setting("lastQueue"); store.Setting("lastQueue", "");
        void Drain() { var frame = new DispatcherFrame(); Dispatcher.CurrentDispatcher.BeginInvoke(DispatcherPriority.Background, () => frame.Continue = false); Dispatcher.PushFrame(frame); }
        var queueMenu = (PlayerMenuPopup)window.FindName("PlayerQueueMenu");
        Call("ShowPage", "Room"); Call("ShowPlayerControls");
        for (var wait = 0; wait < 200 && !queueMenu.IsLoaded; wait++) { Drain(); Thread.Sleep(10); }
        queueMenu.IsOpen = true; Drain();
        var sizer = (MenuSizer)queueMenu.Child; var menuCard = (FrameworkElement)sizer.Child;
        for (var wait = 0; wait < 200 && menuCard.ActualHeight == 0; wait++) { Drain(); Thread.Sleep(10); }
        var episodesHeight = menuCard.ActualHeight;
        Call("QueueModeOnClicked", window, new RoutedEventArgs());
        Drain(); // Anything queued to open the picker has run by now.
        var resizeStarted = sizer.IsResizing;
        for (var wait = 0; wait < 50 && !resizeStarted; wait++) { Drain(); Thread.Sleep(10); resizeStarted = sizer.IsResizing; }
        for (var wait = 0; wait < 200 && sizer.IsResizing; wait++) { Drain(); Thread.Sleep(10); }
        menuCard.Measure(new Size(menuCard.ActualWidth + menuCard.Margin.Left + menuCard.Margin.Right, double.PositiveInfinity));
        check((resizeStarted || !SystemParameters.ClientAreaAnimation) && !sizer.IsResizing && double.IsNaN(menuCard.Height) &&
            Math.Abs(menuCard.ActualHeight - (menuCard.DesiredSize.Height - menuCard.Margin.Top - menuCard.Margin.Bottom)) < 1 && sizer.ActualHeight >= menuCard.DesiredSize.Height - 1,
            $"switching modes eases the queue menu from {episodesHeight:F0} to its new height inside a popup that holds it");
        check(queueMenu.IsOpen && !picker.IsDropDownOpen && ((FrameworkElement)window.FindName("QueuePickerRow")).Visibility == Visibility.Visible,
            "switching to queue mode shows the queue picker without opening it");
        queueMenu.CloseNow(); Call("ShowPage", "Queues");
        Call("QueueModeOffClicked", window, new RoutedEventArgs()); store.Setting("lastQueue", lastQueue ?? "");
        var card = new LibraryCardView(new(media[0].Title, "", null, media[0], "movie"));
        var cards = (ObservableCollection<LibraryCardView>)Field("libraryCards"); cards.Add(card);
        var watchedButton = new System.Windows.Controls.Button { DataContext = card };
        var watchedClick = new RoutedEventArgs(System.Windows.Controls.Button.ClickEvent);
        Call("ToggleCardWatched", watchedButton, watchedClick);
        check(card.IsWatched && store.Setting("watched:" + media[0].Id) == "true" && watchedClick.Handled,
            "card action marks watched immediately without opening the video's details");
        Call("ToggleCardWatched", watchedButton, new RoutedEventArgs(System.Windows.Controls.Button.ClickEvent));
        check(!card.IsWatched && store.Setting("watched:" + media[0].Id) == "false",
            "card action clears watched state immediately");
        cards.Remove(card);
        var episode = ((IEnumerable<MediaItem>)Field("items")).First(item => item.Series is not null && item.Season == 1);
        var seasonCard = new LibraryCardView(new("Season 1", "", null, episode, "season", 1)); cards.Add(seasonCard);
        watchedButton.DataContext = seasonCard; Call("ToggleCardWatched", watchedButton, new RoutedEventArgs(System.Windows.Controls.Button.ClickEvent));
        var showEpisodes = ((IEnumerable<MediaItem>)Field("items")).Where(item => LibraryIdentity.SameShow(item, episode)).ToArray();
        check(seasonCard.IsWatched && showEpisodes.Where(item => item.Season == 1).All(item => store.Setting("watched:" + item.Id) == "true") &&
            showEpisodes.Where(item => item.Season != 1).All(item => store.Setting("watched:" + item.Id) != "true"),
            "season checkmark toggles only that season's episodes");
        var showCard = new LibraryCardView(new(episode.Series!, "", null, episode, "series")); cards.Add(showCard);
        // Show and season cards light their artwork with how much has been watched, as film cards do. A card of its own, so
        // the show card below still starts unwatched for its checkmark.
        var showProbe = new LibraryCardView(new(episode.Series!, "", null, episode, "series"));
        Call("UpdateCardPlayback", showProbe);
        var localEpisodes = showEpisodes.Where(item => !item.IsVirtual && !item.IsExtra).ToArray();
        check(seasonCard.ShowsPlaybackBar && seasonCard.Progress == 100 && seasonCard.PlaybackLabel == "Watched" &&
            (localEpisodes.All(item => item.Season == 1)
                ? showProbe.IsWatched && showProbe.Progress == 100 && showProbe.ShowsPlaybackBar
                : showProbe.ShowsPlaybackBar && showProbe.Progress is > 0 and < 100 && showProbe.PlaybackLabel.Contains("% · ") && showProbe.PlaybackLabel.EndsWith(" episodes")),
            $"show and season cards show how much has been watched (show: {showProbe.Progress:F0}%, \"{showProbe.PlaybackLabel}\")");
        watchedButton.DataContext = showCard; Call("ToggleCardWatched", watchedButton, new RoutedEventArgs(System.Windows.Controls.Button.ClickEvent));
        check(showCard.IsWatched && showEpisodes.All(item => store.Setting("watched:" + item.Id) == "true"),
            "show checkmark marks every season watched");
        Call("ToggleCardWatched", watchedButton, new RoutedEventArgs(System.Windows.Controls.Button.ClickEvent));
        check(!showCard.IsWatched && !seasonCard.IsWatched && showEpisodes.All(item => store.Setting("watched:" + item.Id) == "false"),
            "show checkmark clears all watched episode and season states");
        cards.Remove(seasonCard); cards.Remove(showCard);
    }

    private static void CheckRoomSettings(MainWindow window, LibraryStore store, Action<bool, string> Check)
    {
        var rooms = (ObservableCollection<SavedRoom>)typeof(MainWindow).GetField("savedRooms", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!;
        var first = new SavedRoom("room-one", "Movie night", "https://room.test", new string('A', 24), new string('1', 64));
        var second = new SavedRoom("room-two", "Anime night", first.Server, new string('B', 24), new string('2', 64));
        var guest = new SavedRoom("room-guest", "Friend's room", first.Server, new string('C', 24));
        rooms.Add(first); rooms.Add(second); rooms.Add(guest);
        var list = (System.Windows.Controls.ListBox)window.FindName("SavedRoomsList");
        var controls = (System.Windows.Controls.Primitives.ToggleButton)window.FindName("SavedRoomSharedControls");
        list.SelectedItem = first;
        // With nothing watched yet, the hero still shows the selected room with a placeholder instead of hiding.
        string HeroText(string name) => ((System.Windows.Controls.TextBlock)window.FindName(name)).Text;
        FrameworkElement HeroPart(string name) => (FrameworkElement)window.FindName(name);
        Check(HeroPart("RoomHero").Visibility == Visibility.Visible && HeroText("RoomHeroLiveText") == "Away" && HeroText("RoomHeroTitle") == "Nothing watched here yet" &&
            ((System.Windows.Controls.Button)window.FindName("RoomHeroResume")).Content as string == "Join" &&
            ((System.Windows.Controls.Button)window.FindName("RoomHeroSecondary")).Content as string == "Copy code" && HeroPart("RoomHeroSecondary").Visibility == Visibility.Visible &&
            HeroPart("RoomHeroBadge").Visibility == Visibility.Visible && HeroText("RoomHeroBadgeText") == "M", "an unused room shows its hero with Join, Copy code and its initial");
        list.SelectedItem = guest;
        Check(HeroText("RoomHeroLiveText") == "Away" && ((System.Windows.Controls.Button)window.FindName("RoomHeroResume")).Content as string == "Join" &&
            HeroPart("RoomHeroSecondary").Visibility == Visibility.Visible && HeroText("RoomHeroBadgeText") == "F", "a room someone else created offers the same Join and Copy code");
        Check(HeroPart("SavedRoomHostControls").Visibility == Visibility.Visible && System.Windows.Controls.Grid.GetRow(HeroPart("SavedRoomActions")) == 2 &&
            HeroText("SavedRoomGuestHeading") == "People" && HeroText("SavedRoomSessionTitle") == "Nothing watched here yet" &&
            ((System.Windows.Controls.Button)window.FindName("ConnectSavedRoomButton")).Content as string == "Join" && HeroText("SavedRoomStatus") == "Not connected" &&
            HeroText("SavedRoomInviteHint").EndsWith("Anyone with the code can join", StringComparison.Ordinal) &&
            window.FindName("CopySavedInviteButton") is null && ((System.Windows.Controls.Button)window.FindName("CopySavedCodeButton")).IsEnabled &&
            HeroText("SavedRoomVoiceText") == "Join voice" && ((System.Windows.Controls.Button)window.FindName("SavedRoomVoiceButton")).IsEnabled && HeroPart("SavedRoomVoiceMute").Visibility != Visibility.Visible,
            "every room has the same tiles: people, what others may do with your video, a code anyone can use, and voice one click away");
        list.SelectedItem = first;
        Check(HeroText("SavedRoomCode") == "AAAAAA AAAAAA AAAAAA AAAAAA" && HeroPart("SavedRoomHostControls").Visibility == Visibility.Visible &&
            HeroText("SavedRoomGuestHeading") == "People", "a room shows its grouped code and the permissions tile");
        string Initials(string text, int count) => (string)typeof(MainWindow).GetMethod("Initials", BindingFlags.NonPublic | BindingFlags.Static)!.Invoke(null, [text, count])!;
        Check(Initials("Spy x Family · S1E4", 2) == "SF" && Initials("The Office", 2) == "O" && Initials("holiday_video_2019 mkv", 2) == "HV" && Initials("!!!", 2) == "?",
            "title cards use the leading words' initials");
        int Hue(string title) => (int)typeof(MainWindow).GetMethod("TitleHue", BindingFlags.NonPublic | BindingFlags.Static)!.Invoke(null, [title])!;
        Check(Hue("Dune") == 292 && Hue("Arrival") == 92, "a title keeps the same card colour across sessions");
        list.SelectedItem = first;
        Check(controls.IsEnabled && controls.IsChecked == true, "others may play, pause and seek what you play unless you turn that off");
        controls.IsChecked = false;
        var browsing = (System.Windows.Controls.CheckBox)window.FindName("SavedRoomLibraryBrowsing");
        Check(browsing.IsEnabled && browsing.IsChecked == false, "letting others browse your library is a room setting and defaults off");
        browsing.IsChecked = true;
        Check(store.Setting("room:" + first.Server + ":" + first.Code + ":libraryBrowsing") == "true", "library permission persists per room while away from it");
        typeof(MainWindow).GetMethod("SavedRoomControlsChanged", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, [controls, new RoutedEventArgs()]);
        Check(store.Setting("room:" + first.Server + ":" + first.Code + ":sharedControls") == "false", "a room setting changed while away saves immediately");
        list.SelectedItem = second;
        Check(browsing.IsChecked == false, "library permission is isolated between saved rooms");
        Check(controls.IsChecked == true, "each room has an independent shared-controls setting");
        list.SelectedItem = first;
        Check(controls.IsChecked == false, "returning to a saved room restores its control setting");
        list.SelectedItem = guest;
        Check(browsing.IsEnabled && controls.IsEnabled, "in a room someone else created, what others may do with your video is still yours to choose");
        var rename = (System.Windows.Controls.Button)window.FindName("RenameSavedRoomButton");
        Check(!rename.IsEnabled && rename.Visibility != Visibility.Visible, "only a room's creator is offered Rename");
        typeof(MainWindow).GetMethod("RenameHostRoom", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, [guest, "Guest override"]);
        Check(rooms.Single(x => x.Id == guest.Id).Name == guest.Name, "someone who did not create a room cannot rename it through its handler");
        list.SelectedItem = first;
        Check(rename.IsEnabled, "a room's creator can rename it while away");
        typeof(MainWindow).GetMethod("RenameHostRoom", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, [first, "New movie night"]);
        Check(rooms.Single(x => x.Id == first.Id).Name == "New movie night" && Wire.Read<SavedRoom[]>(store.Setting("rooms")!).Single(x => x.Id == first.Id).Name == "New movie night",
            "a rename made while away is saved, to be sent when its creator next enters");
        var roomField = typeof(MainWindow).GetField("room", BindingFlags.NonPublic | BindingFlags.Instance)!;
        var previousRoom = roomField.GetValue(window);
        var waitingClient = new RoomClient();
        var waitingSnapshot = new RoomSnapshot([new("host", "Host", true, true), new("guest", "Guest", false, true)], null, null, false, [], Name: "Host's shared name");
        typeof(RoomClient).GetProperty(nameof(RoomClient.ServerAddress))!.SetValue(waitingClient, guest.Server);
        typeof(RoomClient).GetProperty(nameof(RoomClient.Identity))!.SetValue(waitingClient, new Welcome(guest.Code, "guest", false, [], false));
        typeof(RoomClient).GetProperty(nameof(RoomClient.Snapshot))!.SetValue(waitingClient, waitingSnapshot);
        roomField.SetValue(window, waitingClient);
        try
        {
            list.SelectedItem = guest;
            typeof(MainWindow).GetMethod("SyncCurrentRoomName", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, [waitingSnapshot]);
            Check(((System.Windows.Controls.TextBlock)window.FindName("SavedRoomHeading")).Text == waitingSnapshot.Name &&
                rooms.Single(x => x.Id == guest.Id).Name == waitingSnapshot.Name && !rename.IsEnabled,
                "someone who entered replaces their room-code label with the room's name and cannot rename it");
            Check(Wire.Read<SavedRoom[]>(store.Setting("rooms")!).Single(x => x.Id == guest.Id).Name == waitingSnapshot.Name,
                "the room's name is saved for the next app launch");
            Check(HeroText("SavedRoomStatus") == "You're in this room" && ((System.Windows.Controls.Button)window.FindName("ConnectSavedRoomButton")).Content as string == "Open player" &&
                HeroPart("DisconnectSavedRoomButton").Visibility == Visibility.Visible && ((System.Windows.Controls.Button)window.FindName("DisconnectSavedRoomButton")).Content as string == "Leave",
                "the room the app is in says so and offers Leave");
            var peopleRows = ((System.Windows.Controls.ItemsControl)window.FindName("SavedRoomGuests")).Items.Cast<object>().Select(row => (
                Name: (string)row.GetType().GetProperty("Name")!.GetValue(row)!, Status: (string)row.GetType().GetProperty("Status")!.GetValue(row)!,
                Remove: (Visibility)row.GetType().GetProperty("RemoveVisibility")!.GetValue(row)!)).ToArray();
            Check(peopleRows.Select(row => row.Name).SequenceEqual(["Host", "Guest (you)"]) && peopleRows.All(row => row.Status == "Here" && row.Remove != Visibility.Visible) && HeroText("SavedRoomGuestCount") == "2 here",
                "the people tile lists everyone in the room, with nothing to approve and no Remove for someone who did not create it");
            void RefreshLibraryUi() => typeof(MainWindow).GetMethod("RefreshSharedLibrary", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, []);
            bool Browsing() => typeof(MainWindow).GetField("browsedOwner", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window) is not null;
            var offer = (FrameworkElement)window.FindName("StreamerLibraryOffer");
            var browseButton = (System.Windows.Controls.Button)window.FindName("BrowseStreamerLibraryButton");
            RefreshLibraryUi();
            Check(((FrameworkElement)window.FindName("GuestLibraryStatus")).Visibility != Visibility.Visible && offer.Visibility != Visibility.Visible &&
                ((FrameworkElement)window.FindName("LocalLibraryContent")).Visibility == Visibility.Visible,
                "in a room, the Library tab keeps showing your own library");
            ((TaskCompletionSource)typeof(RoomClient).GetField("directConnected", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(waitingClient)!).TrySetResult();
            var busy = waitingSnapshot with { LibraryBrowsing = true, LibraryActivity = new("other", "Alice", "Example", "pilot", Wire.Now) };
            typeof(RoomClient).GetProperty(nameof(RoomClient.Snapshot))!.SetValue(waitingClient, busy);
            RefreshLibraryUi();
            Check(offer.Visibility == Visibility.Visible && browseButton.Content as string == "Browse Host’s library" && !Browsing() &&
                ((System.Windows.Controls.TextBlock)window.FindName("StreamerLibraryOfferText")).Text == "Host lets the room browse their library",
                "when whoever holds the streaming role shares their library, the Library tab offers to browse it");
            typeof(MainWindow).GetMethod("ShowPage", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, ["Library"]);
            typeof(MainWindow).GetMethod("BrowseStreamerLibrary", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, [browseButton, new RoutedEventArgs()]);
            Check(Browsing() && ((FrameworkElement)window.FindName("GuestLibraryStatus")).Visibility == Visibility.Visible && browseButton.Content as string == "Back to my library" &&
                ((FrameworkElement)window.FindName("LocalLibraryContent")).Visibility == Visibility.Visible,
                "browsing someone's library uses the regular library layout within the Library tab, with a way back");
            Check(!(bool)typeof(MainWindow).GetField("guestBrowsePending", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)! &&
                ((System.Windows.Controls.TextBlock)window.FindName("GuestLibraryStatus")).Text.Contains("Alice"), "busy library identifies who is browsing and locks the browse action");
            typeof(RoomClient).GetProperty(nameof(RoomClient.Snapshot))!.SetValue(waitingClient, busy with { LibraryActivity = null });
            RefreshLibraryUi();
            Check(!((System.Windows.Controls.TextBlock)window.FindName("GuestLibraryStatus")).Text.Contains("Alice"), "released browsing slot becomes available without reconnecting");
            var pageField = typeof(MainWindow).GetField("currentPage", BindingFlags.NonPublic | BindingFlags.Instance)!;
            var previousPage = pageField.GetValue(window);
            typeof(MainWindow).GetMethod("ShowPage", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, ["Library"]);
            typeof(RoomClient).GetProperty(nameof(RoomClient.Snapshot))!.SetValue(waitingClient, busy with { LibraryActivity = new("guest", "Guest", "All titles", "", Wire.Now) });
            var requestNumber = (long)typeof(MainWindow).GetField("guestBrowseRequest", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!;
            var catalog = new LibraryBrowsePage([
                new("1", "The Grand Budapest Hotel", "Movie · 2014", "movie", null, "A concierge and his lobby boy become unlikely friends during a journey across a changing Europe."),
                new("2", "Cowboy Bebop", "1 season · 26 episodes", "series", null, "A crew of bounty hunters travels through the solar system."),
                new("3", "Severance", "2 seasons · 19 episodes", "series", null, "Office workers discover the consequences of separating their memories.")], 3, 0, "All titles");
            var dispatch = typeof(MainWindow).GetMethod("OnRoomMessage", BindingFlags.NonPublic | BindingFlags.Instance)!;
            void Receive(WireMessage message) => ((Task)dispatch.Invoke(window, [message])!).GetAwaiter().GetResult();
            Receive(new WireMessage("catalog-page", Sender: "host", Number: requestNumber, Data: Wire.Serialize(catalog)));
            var entries = (System.Windows.Controls.ItemsControl)window.FindName("PosterGrid");
            Check(entries.Items.Count == 3, "active guest renders host catalog cards in the Library tab");
            Receive(new WireMessage("catalog-page", Sender: "host", Number: requestNumber - 1, Data: Wire.Serialize(catalog with { Entries = [] })));
            Check(entries.Items.Count == 3, "stale library responses cannot replace current results");
            typeof(MainWindow).GetField("guestBrowsePending", BindingFlags.NonPublic | BindingFlags.Instance)!.SetValue(window, true);
            Receive(new WireMessage("catalog-error", Sender: "host", Number: requestNumber, Text: "The host has no available titles."));
            Check(((System.Windows.Controls.TextBlock)window.FindName("GuestLibraryStatus")).Text == "The host has no available titles." &&
                !(bool)typeof(MainWindow).GetField("guestBrowsePending", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!, "catalog error dispatch ends loading and displays the host response");
            Receive(new WireMessage("catalog-page", Sender: "host", Number: requestNumber, Data: Wire.Serialize(catalog)));
            window.UpdateLayout();
            var bitmap = new System.Windows.Media.Imaging.RenderTargetBitmap((int)window.ActualWidth, (int)window.ActualHeight, 96, 96, System.Windows.Media.PixelFormats.Pbgra32);
            bitmap.Render(window);
            var encoder = new System.Windows.Media.Imaging.PngBitmapEncoder(); encoder.Frames.Add(System.Windows.Media.Imaging.BitmapFrame.Create(bitmap));
            using (var imageFile = File.Create(Path.GetFullPath("artifacts/shared-library-ui.png"))) encoder.Save(imageFile);
            typeof(RoomClient).GetProperty(nameof(RoomClient.Snapshot))!.SetValue(waitingClient, busy with { LibraryBrowsing = false, LibraryActivity = null });
            RefreshLibraryUi();
            Check(!Browsing() && ((FrameworkElement)window.FindName("GuestLibraryStatus")).Visibility != Visibility.Visible && offer.Visibility != Visibility.Visible &&
                !(bool)typeof(MainWindow).GetField("guestBrowsePending", BindingFlags.NonPublic | BindingFlags.Instance)!.GetValue(window)!, "when browsing is turned off, the Library tab returns to your own library with no pending requests");
            typeof(MainWindow).GetMethod("ShowPage", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, [previousPage!]);
        }
        finally
        {
            roomField.SetValue(window, previousRoom);
            typeof(MainWindow).GetMethod("RefreshSharedLibrary", BindingFlags.NonPublic | BindingFlags.Instance)!.Invoke(window, []);
            waitingClient.DisposeAsync().AsTask().GetAwaiter().GetResult();
            list.SelectedItem = rooms.Single(x => x.Id == first.Id);
        }
        Check(!first.ToString().Contains(first.HostKey!), "saved-room accessibility labels exclude the creator's private key");
    }

    private static async Task CheckScrolling(Action<bool, string> check)
    {
        var innerContent = new System.Windows.Controls.Border { Height = 1200 };
        var inner = new System.Windows.Controls.ScrollViewer { Height = 100, Content = innerContent };
        var content = new System.Windows.Controls.StackPanel();
        content.Children.Add(inner);
        content.Children.Add(new System.Windows.Controls.Border { Height = 2000 });
        var outer = new System.Windows.Controls.ScrollViewer { Content = content };
        var host = new Window { Content = outer, Width = 300, Height = 220, Left = -20000, Top = 0, WindowStartupLocation = WindowStartupLocation.Manual };
        host.Show();
        try
        {
            await Task.Delay(50);
            check(PrecisionScrolling.GetEnabled(outer) && PrecisionScrolling.GetEnabled(inner), "precision scrolling is enabled by the application style");
            async Task Flush() { await Dispatcher.CurrentDispatcher.InvokeAsync(() => { }, DispatcherPriority.ApplicationIdle); await Task.Delay(20); }
            void Wheel(System.Windows.UIElement source, int delta) => source.RaiseEvent(new System.Windows.Input.MouseWheelEventArgs(System.Windows.Input.Mouse.PrimaryDevice, Environment.TickCount, delta) { RoutedEvent = System.Windows.UIElement.PreviewMouseWheelEvent });
            var step = SystemParameters.WheelScrollLines < 0 ? inner.ViewportHeight : SystemParameters.WheelScrollLines * 16d;
            inner.ScrollToVerticalOffset(100); await Flush();
            Wheel(innerContent, -6); await Flush();
            check(Math.Abs(inner.VerticalOffset - (100 + step / 20)) < .1 && outer.VerticalOffset == 0, "tiny trackpad delta moves proportionally inside the nearest scroll viewer");
            inner.ScrollToVerticalOffset(100); await Flush();
            for (var index = 0; index < 20; index++) Wheel(innerContent, -6);
            await Flush();
            check(Math.Abs(inner.VerticalOffset - (100 + step)) < .1, "a burst of small trackpad events totals one wheel notch without losing movement");
            Wheel(innerContent, 120); await Flush();
            check(Math.Abs(inner.VerticalOffset - 100) < .1, "reversing scroll direction moves back by the same amount");
            Wheel(innerContent, -240); await Flush();
            check(Math.Abs(inner.VerticalOffset - (100 + step * 2)) < .1, "larger wheel deltas preserve their proportional distance");
            inner.ScrollToBottom(); await Flush();
            Wheel(innerContent, -120); await Flush();
            var outerStep = SystemParameters.WheelScrollLines < 0 ? outer.ViewportHeight : step;
            check(Math.Abs(outer.VerticalOffset - outerStep) < .1, "scrolling at a nested viewer edge continues in its parent");
            var rows = new System.Windows.Controls.StackPanel();
            for (var index = 0; index < 100; index++) rows.Children.Add(new System.Windows.Controls.Border { Height = 20 });
            inner.Content = rows; inner.CanContentScroll = true;
            outer.ScrollToTop(); await Flush(); inner.ScrollToVerticalOffset(10); await Flush();
            var logicalStep = SystemParameters.WheelScrollLines < 0 ? inner.ViewportHeight : SystemParameters.WheelScrollLines;
            if (SystemParameters.WheelScrollLines >= 0 && SystemParameters.WheelScrollLines < 20)
            {
                Wheel(rows, -6); await Flush();
                check(inner.VerticalOffset == 10, "logical lists retain small deltas instead of jumping a full item immediately");
                for (var index = 1; index < 20; index++) { Wheel(rows, -6); await Flush(); }
                check(Math.Abs(inner.VerticalOffset - (10 + logicalStep)) < .1, "logical lists accumulate fractional deltas across separate frames");
            }
        }
        finally { host.Close(); }
    }
}
