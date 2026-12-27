using System.Diagnostics;
using System.IO;
using System.Net.Http;
using System.Security.Cryptography;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Media;
using BlackPearl.Core;
using Microsoft.Win32;

namespace BlackPearl.Desktop;

internal sealed class WindowsTvProtection : ITvKeyProtection
{
    public byte[] Protect(byte[] data, byte[] context) => ProtectedData.Protect(data, context, DataProtectionScope.CurrentUser);
    public byte[] Unprotect(byte[] data, byte[] context) => ProtectedData.Unprotect(data, context, DataProtectionScope.CurrentUser);
}

// A separate window keeps certificate inputs and focus intact across phone host refreshes.
internal sealed class TvSetupWindow : Window
{
    private readonly PhoneRemoteHost host;
    private readonly string pc;
    private readonly string? paired;
    private readonly int port;
    private readonly CancellationTokenSource lifetime = new();
    private readonly StackPanel page = new();
    private readonly TextBlock status = new() { TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center };
    private readonly ScrollViewer scroll = new() { VerticalScrollBarVisibility = ScrollBarVisibility.Auto, HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled };
    private bool busy;

    internal TvSetupWindow(PhoneRemoteHost host, string pc, int port, string? paired = null)
    {
        SetResourceReference(StyleProperty, typeof(Window));
        this.host = host;
        this.pc = pc;
        this.port = port;
        this.paired = paired;
        Title = paired == null ? "Add Samsung TV" : "Manage Samsung TV";
        Width = 540;
        MinWidth = 360;
        MaxHeight = Math.Max(320, SystemParameters.WorkArea.Height - 64);
        // A content-sized window grows downwards from its original position.
        // Keep a stable viewport when moving from Manage TV to the longer form.
        Height = Math.Min(600, MaxHeight);
        MinHeight = 300;
        ShowInTaskbar = false;
        WindowStartupLocation = WindowStartupLocation.CenterOwner;
        var root = new DockPanel { Margin = new(18) };
        var footer = new DockPanel { Margin = new(2, 12, 2, 0) };
        DockPanel.SetDock(footer, Dock.Bottom);
        root.Children.Add(footer);
        var close = new Button { Content = "Close", IsCancel = true, Margin = new(12, 0, 0, 0), VerticalAlignment = VerticalAlignment.Center };
        DockPanel.SetDock(close, Dock.Right);
        footer.Children.Add(close);
        AutomationProperties.SetLiveSetting(status, AutomationLiveSetting.Polite);
        footer.Children.Add(status);
        var card = new Stone { Child = page, Margin = new(2, 2, 10, 6) };
        card.SetResourceReference(StyleProperty, "Card");
        scroll.Content = card;
        root.Children.Add(scroll);
        Content = root;
        Closed += (_, _) => { lifetime.Cancel(); host.Paired -= Paired; installed = null; signing = null; page.Children.Clear(); };
        Start();
    }

    private void Heading(string title, string note)
    {
        page.Children.Clear();
        status.Text = "";
        scroll.ScrollToTop();
        var heading = new TextBlock { Text = title, FontWeight = FontWeights.SemiBold, FontSize = 19, TextWrapping = TextWrapping.Wrap };
        page.Children.Add(heading);
        Hint(note);
    }

    private void Hint(string text)
    {
        var line = new TextBlock { Text = text, TextWrapping = TextWrapping.Wrap, FontSize = 13, Margin = new(0, 9, 0, 0) };
        line.SetResourceReference(TextBlock.ForegroundProperty, "Muted");
        page.Children.Add(line);
    }

    private T Field<T>(string label, T box) where T : Control
    {
        Hint(label);
        AutomationProperties.SetName(box, label);
        box.Margin = new(0, 5, 0, 0);
        page.Children.Add(box);
        return box;
    }

    private void Actions(params (string Text, Action Run)[] actions)
    {
        var row = new WrapPanel { Margin = new(0, 10, 0, 0) };
        foreach (var action in actions)
        {
            var b = new Button { Content = action.Text, Margin = new(0, 6, 8, 0) };
            if (row.Children.Count == 0) b.SetResourceReference(StyleProperty, "Primary");
            b.Click += (_, _) =>
            {
                try { action.Run(); }
                catch (Exception error) { status.Text = Error(error); }
            };
            row.Children.Add(b);
        }
        page.Children.Add(row);
    }

    private static string Error(Exception e) => e switch
    {
        TvSetupException setup => setup.Message,
        OperationCanceledException or TimeoutException => "The TV did not respond in time. Check the address and Developer Mode.",
        HttpRequestException => "Could not download the TV release. Check your connection and try again.",
        InvalidDataException => "Release verification failed. Update BlackPearl on this PC and try again.",
        CryptographicException => "Could not open or verify the signing data. Check the files and their passwords.",
        UnauthorizedAccessException => "Windows denied access to the selected folder or file.",
        _ => "Could not complete this step. Check TV access, installation permission and certificate files."
    };

    private async void Run(string message, Func<CancellationToken, Task> action)
    {
        if (busy) return;
        busy = true;
        page.IsEnabled = false;
        status.Text = message;
        try { await action(lifetime.Token); }
        catch (Exception e) { status.Text = Error(e); }
        finally { page.IsEnabled = true; busy = false; }
    }

    private void Start()
    {
        if (paired != null)
        {
            Heading("Manage Samsung TV", "Open BlackPearl on this TV. The PC will confirm its device ID before setting up local updates.");
            Actions(("Connect to TV", () => Connect(host.ConnectedTvAddress(paired) ?? throw new TvSetupException("Open this paired TV’s app on your home network first."))));
            return;
        }
        Heading("1   Connect your TV", "Connect the TV and this PC to the same home network. Open Apps → App Settings on the TV and enter 12345. Menus vary by TV.");
        Field("Turn on Developer Mode and enter this Host PC IP", new TextBox { Text = pc, IsReadOnly = true });
        Hint("Restart the TV, then find it here or enter its IPv4 address from Network Status.");
        var address = Field("TV address", new TextBox { MaxLength = 15 });
        var found = new WrapPanel();
        page.Children.Add(found);
        Actions(("Find my TV", () => Run("Looking for Samsung TVs…", async ct =>
        {
            found.Children.Clear();
            var addresses = await TvSetup.Find(pc, ct);
            foreach (var ip in addresses)
            {
                var choice = new Button { Content = ip, Margin = new(0, 8, 8, 0) };
                choice.Click += (_, _) => { address.Text = ip; Connect(ip); };
                found.Children.Add(choice);
            }
            status.Text = addresses.Length > 0 ? "Choose your TV’s address." : "No TV replied. Enter its address manually.";
        })), ("Connect", () => Connect(address.Text.Trim())));
    }

    private void Connect(string address) => Run("Reading the TV’s Samsung device ID…", async ct =>
    {
        var target = await Task.Run(() => host.IdentifyTv(address, ct), ct);
        TvSigningProfile? saved = null;
        string note = "";
        try { saved = await Task.Run(() => host.SavedProfile(target), ct); }
        catch (Exception e) when (e is TvSetupException or CryptographicException or InvalidDataException or IOException)
        { note = "The saved signing profile needs renewal. "; }
        if (ct.IsCancellationRequested) return;
        if (saved != null) Confirm(target, saved);
        else Import(target, note);
    });

    private void Import(TvDeviceInfo device, string note = "")
    {
        Heading("2   Import Samsung certificates", note + "For a new profile, use Samsung Certificate Manager on your development computer. Sign in there and add this TV’s device ID. Reuse your original author certificate for updates.");
        Field("Samsung device ID", new TextBox { Text = device.DeviceId, IsReadOnly = true });
        Actions(("Samsung instructions ↗", () => Process.Start(new ProcessStartInfo("https://developer.samsung.com/smarttv/develop/getting-started/setting-up-sdk/creating-certificates.html") { UseShellExecute = true })));
        Hint("Choose your .p12 files and enter their certificate passwords. Never enter your Samsung account password here.");
        string Picker(string title, TextBlock chosen)
        {
            var dialog = new OpenFileDialog { Title = title, Filter = "PKCS#12 certificates|*.p12;*.pfx", CheckFileExists = true };
            if (dialog.ShowDialog(this) != true) return "";
            chosen.Text = Path.GetFileName(dialog.FileName);
            return dialog.FileName;
        }
        Func<string> FileChoice(string name)
        {
            var label = new TextBlock { TextWrapping = TextWrapping.Wrap };
            string path = "";
            Actions((name, () => { var selected = Picker(name, label); if (selected.Length > 0) path = selected; }));
            page.Children.Add(label);
            return () => path;
        }
        var author = FileChoice("Choose author file");
        var ap = Field("Author certificate password", new PasswordBox());
        var distributor = FileChoice("Choose distributor file");
        var dp = Field("Distributor password, if different", new PasswordBox());
        Actions(("Check certificates", () =>
        {
            var a = author(); var d = distributor();
            if (a.Length == 0 || d.Length == 0) throw new TvSetupException("Choose both certificate files.");
            var first = ap.Password; var second = dp.Password.Length == 0 ? first : dp.Password;
            ap.Clear(); dp.Clear();
            Run("Checking the signing profile…", async ct =>
            {
                var profile = await Task.Run(() =>
                {
                    byte[] Read(string path)
                    {
                        using var stream = File.OpenRead(path);
                        if (stream.Length is <= 0 or > 1024 * 1024) throw new TvSetupException("Unexpected certificate size.");
                        var bytes = new byte[stream.Length]; stream.ReadExactly(bytes); return bytes;
                    }
                    return TvSigningProfile.Import(device.DeviceId, Read(a), first, Read(d), second);
                }, ct);
                if (ct.IsCancellationRequested) return;
                Confirm(device, profile);
            });
        }), ("Back", Start));
    }

    private void Confirm(TvDeviceInfo target, TvSigningProfile profile)
    {
        Heading(paired == null ? "3   Install BlackPearl" : "Use local signing", "Samsung TV at " + target.Address + "   ·   Certificates valid until " + profile.Expires.ToLocalTime().ToShortDateString());
        Hint("Your Windows account will protect the keys on this PC. Keep an encrypted backup of the original author certificate.");
        Hint(paired == null ? "BlackPearl will verify the GitHub release, sign it here and install it on your TV. Use Manage TV for an existing pairing."
            : "Local signing replaces any previous update method for this pairing. Automatic updates stay off unless already enabled for local signing.");
        Actions((paired == null ? "Install on TV" : "Save profile", () => Run(paired == null ? "Verifying, signing and installing…" : "Saving the profile…", async ct =>
        {
            await Task.Run(() => host.ConfigureLocalTv(target, profile, paired, ct), ct);
            if (ct.IsCancellationRequested) return;
            if (paired == null) Pair(target, profile);
            else Close();
        })), ("Import another profile", () => Import(target)), ("Back up keys", () => Backup(target, profile)), ("Back", Start));
    }

    private void Backup(TvDeviceInfo device, TvSigningProfile profile)
    {
        Heading("Back up your signing keys", "Choose a new password for the two encrypted .p12 files. Store the backup and password safely.");
        var password = Field("Backup password, at least 12 characters", new PasswordBox());
        var confirmation = Field("Confirm password", new PasswordBox());
        Actions(("Choose folder", () =>
        {
            string value = password.Password;
            if (value.Length < 12 || value != confirmation.Password) throw new TvSetupException("Enter matching passwords of at least 12 characters.");
            var folder = new OpenFolderDialog { Title = "Save an encrypted TV profile backup" };
            if (folder.ShowDialog(this) != true) return;
            password.Clear(); confirmation.Clear();
            Run("Saving encrypted backup…", async ct =>
            {
                await Task.Run(() => profile.BackUp(folder.FolderName, value), ct);
                if (ct.IsCancellationRequested) return;
                Confirm(device, profile);
                status.Text = "Backup saved in a new BlackPearl-TV folder.";
            });
        }), ("Back", () => Confirm(device, profile)));
    }

    private TvDeviceInfo? installed;
    private TvSigningProfile? signing;
    private void Pair(TvDeviceInfo device, TvSigningProfile profile)
    {
        if (lifetime.IsCancellationRequested) return;
        installed = device; signing = profile;
        host.Paired += Paired;
        Heading("4   Pair your TV", "The installer reported success. Open BlackPearl on the TV. Enter the address below and choose Show pairing code.");
        Field("PC address for playback", new TextBox { Text = $"{pc}:{port}", IsReadOnly = true });
        var code = Field("TV pairing code", new TextBox { MaxLength = 48 });
        Hint("You can also scan the code in BlackPearl Mobile under Play on → Pair a TV.");
        Actions(("Pair TV", () => status.Text = host.EnrollTv(code.Text.Replace(" ", "").Replace("-", ""))
            ? "Waiting for the TV for up to two minutes…" : "Enter the 32 characters shown on the TV."));
    }

    private void Paired(PairedPhone device)
    {
        if (!device.Television) return;
        Dispatcher.BeginInvoke(() =>
        {
            if (lifetime.IsCancellationRequested || installed == null || signing == null ||
                host.ConnectedTvAddress(device.Id) != installed.Address) return;
            host.Paired -= Paired;
            Heading("TV paired", "Save the signing profile to check for TV updates from this PC. You can turn on automatic updates later under Paired phones and TVs.");
            Actions(("Save for updates", () => Run("Saving…", async ct =>
            {
                var target = installed; var profile = signing;
                await Task.Run(() => host.ConfigureLocalTv(target, profile, device.Id, ct), ct);
                if (ct.IsCancellationRequested) return;
                Close();
            })));
        });
    }
}
