using System.IO;
using System.Windows;
using System.Windows.Input;
using BlackPearl.Core;

namespace BlackPearl.Desktop;
public partial class App : Application
{
    public static string DataDirectory => Program.DataDirectory;
    private readonly CancellationTokenSource handoff = new();
    protected override void OnStartup(StartupEventArgs e)
    {
        // Program.Main has already handed a video to a running app; this process shows its own window.
        var openedFile = Program.OpenedFile; var primary = Program.Primary;
        // A video opened at launch starts the native player while the window is built.
        if (openedFile is not null) Desktop.MainWindow.StartPlayerEarly();
        // The library, scrolling and animations draw on the GPU. Surfaces layered over the native video
        // (LibVLC's see-through control window and the player menus) keep the software surface for reliable
        // interop on hybrid GPUs. Remote desktops, GPUs without hardware rendering and BLACKPEARL_RENDER=software
        // draw everything in software. libVLC uses hardware video decoding either way.
        if (SoftwareRendering)
            System.Windows.Media.RenderOptions.ProcessRenderMode = System.Windows.Interop.RenderMode.SoftwareOnly;
        else
            EventManager.RegisterClassHandler(typeof(Window), FrameworkElement.LoadedEvent, new RoutedEventHandler((sender, _) =>
            {
                if (sender is Window { } window && window.GetType().Name == "ForegroundWindow") UseSoftwareSurface(window);
            }));
        Directory.CreateDirectory(DataDirectory);
        PlaybackDiagnostics.Initialize(Path.Combine(DataDirectory, "logs"));
        PlaybackDiagnostics.Record("app-start", new { version = typeof(App).Assembly.GetName().Version?.ToString(), os = Environment.OSVersion.VersionString });
        DispatcherUnhandledException += (_, args) =>
        {
            PlaybackDiagnostics.Record("ui-error", new { error = args.Exception.GetType().Name, stack = args.Exception.StackTrace });
            File.AppendAllText(Path.Combine(DataDirectory, "errors.log"), DateTime.UtcNow + " " + args.Exception + Environment.NewLine);
            args.Handled = true;
            // One notice at a time: an error that repeats while the notice is open is only logged, and reported once.
            if (InAppDialog.Open.Any(dialog => dialog.Title == "Something went wrong")) return;
            CrashReports.CaptureUiError(args.Exception);
            if (MainWindow is { IsLoaded: true } window) Dialogs.Alert(window, "Something went wrong", args.Exception.Message);
            else MessageBox.Show(args.Exception.Message, "BlackPearl", MessageBoxButton.OK, MessageBoxImage.Warning);
        };
        // Only the app's own focus rings mark keyboard focus (FocusRing, and SoftFocusRing or ChipFocusRing on pebbles); WPF's dotted
        // rectangles never draw.
        EventManager.RegisterClassHandler(typeof(FrameworkElement), Keyboard.PreviewGotKeyboardFocusEvent, new KeyboardFocusChangedEventHandler((sender, _) =>
        {
            if (sender is FrameworkElement { FocusVisualStyle: { } style } element && !IsAppFocusRing(style)) element.FocusVisualStyle = null;
        }));
        base.OnStartup(e);
        if (e.Args.Contains("--updated"))
        {
            EventManager.RegisterClassHandler(typeof(Window), FrameworkElement.LoadedEvent, new RoutedEventHandler((sender, _) =>
            {
                if (sender is MainWindow)
                {
                    var directory = Path.Combine(Program.DefaultDataDirectory, "updates"); Directory.CreateDirectory(directory);
                    File.WriteAllText(Path.Combine(directory, "ready"), "ready");
                }
            }));
        }
        // A video opened at launch starts in the player; the library loads behind it.
        var window = new MainWindow(openedFile); MainWindow = window;
        if (primary) TakeOpenedFiles(window);
        window.Show();
        if (Program.OpenDownloads) window.ShowDownloads();
    }
    // Videos opened from Explorer, and notifications' Review buttons, come to this window: the library's running app,
    // from launch or once the window that was took it over (MainWindow.WaitForLibrary).
    internal void TakeOpenedFiles(MainWindow window) => OpenFileHandoff.Listen(path => window.Dispatcher.BeginInvoke(() =>
    {
        if (path == OpenFileHandoff.DownloadsRequest) window.ShowDownloads(); else window.OpenFile(path);
    }), handoff.Token);
    // The focus rings App.xaml defines, which keyboard focus keeps; any other focus visual is taken off.
    public static bool IsAppFocusRing(Style style) => Current?.Resources is { } resources &&
        (ReferenceEquals(style, resources["FocusRing"]) || ReferenceEquals(style, resources["SoftFocusRing"]) || ReferenceEquals(style, resources["ChipFocusRing"]) || ReferenceEquals(style, resources["WellFocusRing"]) || ReferenceEquals(style, resources["ThreadFocusRing"]) || ReferenceEquals(style, resources["ThreadOptionFocusRing"]));
    public static bool SoftwareRendering { get; } = AppEnvironment.Get("RENDER") is { } mode
        ? !mode.Equals("hardware", StringComparison.OrdinalIgnoreCase)
        : SystemParameters.IsRemoteSession || System.Windows.Media.RenderCapability.Tier >> 16 == 0;
    public static void UseSoftwareSurface(System.Windows.Media.Visual visual)
    {
        if (System.Windows.Interop.HwndSource.FromVisual(visual) is System.Windows.Interop.HwndSource { CompositionTarget: { } target })
            target.RenderMode = System.Windows.Interop.RenderMode.SoftwareOnly;
    }
    protected override void OnExit(ExitEventArgs e)
    {
        handoff.Cancel();
        PlaybackDiagnostics.Record("app-exit", new { e.ApplicationExitCode });
        try { PlaybackDiagnostics.FlushAsync().Wait(TimeSpan.FromSeconds(2)); } catch { }
        base.OnExit(e);
    }
}
