using System.Collections.Concurrent;
using System.Collections.ObjectModel;
using System.IO;
using System.Reflection;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using BlackPearl.Core;
using BlackPearl.Desktop;

// The sidebar's library picker in a room, in the real window: everyone in the room is listed, those who share their
// library first and those who don't greyed out below with the reason, and choosing one shows their library. Drawn open
// and folded, with its menu, a highlighted row, a long name and the Rooms page's sharing switch. The room is a detached
// fixture; no room service is used and no personal library is read.
static class LibraryPickerChecks
{
    public static async Task Run(MainWindow window, LibraryStore store, string directory, Action<bool, string> check)
    {
        const BindingFlags flags = BindingFlags.Instance | BindingFlags.NonPublic;
        object? Field(string name) => typeof(MainWindow).GetField(name, flags)!.GetValue(window);
        object? Call(string name, params object?[] args) => typeof(MainWindow).GetMethod(name, flags)!.Invoke(window, args);
        T Control<T>(string name) where T : class => (T)window.FindName(name);
        var dpi = VisualTreeHelper.GetDpi(window);
        var shots = Path.GetFullPath(Path.Combine("artifacts", "library-picker", $"{dpi.DpiScaleX * 100:F0}")); Directory.CreateDirectory(shots);
        void Save(FrameworkElement element, string file)
        {
            var scale = VisualTreeHelper.GetDpi(element);
            var bitmap = new RenderTargetBitmap((int)Math.Ceiling(element.ActualWidth * scale.DpiScaleX), (int)Math.Ceiling(element.ActualHeight * scale.DpiScaleY), scale.PixelsPerInchX, scale.PixelsPerInchY, PixelFormats.Pbgra32);
            var picture = new DrawingVisual();
            using (var context = picture.RenderOpen())
            {
                var bounds = new Rect(0, 0, element.ActualWidth, element.ActualHeight);
                context.DrawRectangle(new SolidColorBrush(Color.FromRgb(0x0B, 0x0B, 0x0E)), null, bounds);
                context.DrawRectangle(new VisualBrush(element) { Stretch = Stretch.None, AlignmentX = AlignmentX.Left, AlignmentY = AlignmentY.Top }, null, bounds);
            }
            bitmap.Render(picture);
            var encoder = new PngBitmapEncoder(); encoder.Frames.Add(BitmapFrame.Create(bitmap));
            using var stream = File.Create(Path.Combine(shots, file + ".png")); encoder.Save(stream);
        }
        async Task Settle(int ms = 450) { await Task.Delay(ms); window.UpdateLayout(); }

        // Sam is in a room with Alex, who streams and shares; someone with a long name who shares and whose library Jo is
        // browsing; Bea, who doesn't share; Dana, whose app is from before sharing; and Eli, still connecting.
        var client = new RoomClient(store);
        Participant[] people = [new("me", "Sam", false, true), new("alex", "Alex", true, true), new("long", "Christopher-Alexander Montgomery", false, true),
            new("bea", "Bea", false, true), new("dana", "Dana", false, true), new("eli", "Eli", false, true), new("pending", "Pending", false, false)];
        typeof(RoomClient).GetProperty("Identity")!.SetValue(client, new Welcome("FIXTURE", "me", false, [], false));
        typeof(RoomClient).GetProperty("Snapshot")!.SetValue(client, new RoomSnapshot(people, null, null, false));
        ((TaskCompletionSource)typeof(RoomClient).GetField("directConnected", flags)!.GetValue(client)!).SetResult();
        var negotiated = (ConcurrentDictionary<string, byte>)typeof(RoomClient).GetField("negotiated", flags)!.GetValue(client)!;
        foreach (var id in new[] { "alex", "long", "bea", "dana" }) negotiated[id] = 0;
        var libraries = (ConcurrentDictionary<string, LibraryShareInfo>)typeof(RoomClient).GetField("peerLibraries", flags)!.GetValue(client)!;
        libraries["alex"] = new(true, null); libraries["bea"] = new(false, null);
        libraries["long"] = new(true, new("jo", "Jo", "All titles", "", 0));
        typeof(MainWindow).GetField("room", flags)!.SetValue(window, client);
        try
        {
            Call("ShowPage", "Library"); Call("RefreshSharedLibrary");
            await Settle();
            var button = Control<Button>("LibraryPickerButton");
            var label = Control<TextBlock>("LibraryPickerLabel");
            var rail = Control<FrameworkElement>("Rail");
            check(button.Visibility == Visibility.Visible && label.Text == "My library", "in a room, the sidebar shows whose library is browsed, starting with the user's own");
            Save(rail, "1-rail-own");
            // The picker's icon sits in the column of the other entries' icons.
            var home = (Panel)Control<Button>("HomeNav").Content;
            var iconX = Control<TextBlock>("LibraryPickerIcon").TranslatePoint(new Point(), rail).X;
            var homeX = home.Children[0].TranslatePoint(new Point(), rail).X;
            check(Math.Abs(iconX - homeX) < 0.01, $"the picker's icon lines up with the other entries' icons ({iconX:F2} and {homeX:F2})");

            // Opened with a real click, as the user opens it, when this session has a desktop to send input to. Without one
            // (a locked screen, or a session with no input desktop) the picker is driven through its handlers, and the checks
            // only real input can make are left out and listed.
            var real = Input.Available;
            if (real) { Input.Foreground(window); await Input.Click(button); }
            else { Console.WriteLine("NOT CHECKED: no input desktop here; keyboard, hover, tooltip and click-away checks need real input."); Call("LibraryPickerClick", button, new RoutedEventArgs()); }
            await Settle();
            var menu = (ContextMenu)button.ContextMenu!;
            check(menu.IsOpen, "the picker opens its menu");
            var rows = menu.Items.OfType<MenuItem>().ToArray();
            string Name(MenuItem item) => ((TextBlock)((StackPanel)((DockPanel)item.Header).Children[1]).Children[0]).Text;
            string? Note(MenuItem item) => ((StackPanel)((DockPanel)item.Header).Children[1]).Children.Count > 1 ? ((TextBlock)((StackPanel)((DockPanel)item.Header).Children[1]).Children[1]).Text : null;
            check(rows.Select(Name).SequenceEqual(["My library", "Alex’s library", "Christopher-Alexander Montgomery’s library", "Bea’s library", "Dana’s library", "Eli’s library"]),
                "the menu lists the user's own library, then everyone sharing theirs, then everyone else; people waiting to be let in are left out");
            check(rows.Take(3).All(row => row.IsEnabled && row.Opacity == 1) && rows.Skip(3).All(row => !row.IsEnabled && row.Opacity < 0.5),
                "people who don't share their library can't be chosen");
            check(Note(rows[3]) == "Library sharing disabled" && (string)rows[3].ToolTip == "Library sharing disabled" && ToolTipService.GetShowOnDisabled(rows[3]),
                "someone who doesn't share says why, below their name and on hover");
            check(Note(rows[2]) == "Jo is browsing it now" && Note(rows[4]) == "Library sharing needs a BlackPearl update" && Note(rows[5]) == "Connecting…",
                "a busy library, an app from before sharing and a connection still opening each say so");
            // The menu is a window of its own: measure where it is drawn.
            var topLeft = menu.PointToScreen(new Point()); var bottomRight = menu.PointToScreen(new Point(menu.ActualWidth, menu.ActualHeight));
            var buttonBottom = button.PointToScreen(new Point(0, button.ActualHeight)).Y;
            var work = SystemParameters.WorkArea; var pixels = VisualTreeHelper.GetDpi(menu).DpiScaleY;
            check(topLeft.Y >= buttonBottom - 12 * pixels && bottomRight.Y <= work.Bottom * pixels + 1 && topLeft.X >= work.Left * pixels - 1,
                $"the menu opens below the picker, on the screen ({topLeft.X:F0},{topLeft.Y:F0} to {bottomRight.X:F0},{bottomRight.Y:F0}; picker ends at {buttonBottom:F0})");
            foreach (var row in rows)
            {
                var text = (StackPanel)((DockPanel)row.Header).Children[1];
                foreach (var line in text.Children.OfType<TextBlock>())
                {
                    line.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
                    var trimmed = line.DesiredSize.Width > line.ActualWidth + 0.5;
                    check(!trimmed || line.Text.StartsWith("Christopher"), $"\"{line.Text}\" fits its row");
                }
            }
            Save(menu, "2-menu-card");
            if (real) await RealInput();
            else
            {
                rows[1].RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent)); menu.IsOpen = false; await Settle();
            }
            async Task RealInput()
            {
            // The keyboard moves down the menu through the people who share, and past them: the people who don't share
            // can't take focus.
            var downs = 0;
            while (!rows[1].IsHighlighted && downs++ < 4) { await Input.Key(Input.Down); await Settle(120); }
            check(rows[1].IsHighlighted && rows[1].IsKeyboardFocused, $"the keyboard moves through the people who share ({downs} presses)");
            Save(menu, "3-menu-keyboard");
            for (var i = 0; i < 4; i++) { await Input.Key(Input.Down); await Settle(80); }
            check(rows.Skip(3).All(row => !row.IsKeyboardFocused && !row.IsHighlighted), "the keyboard skips people who don't share");
            // Pointing at someone greyed out says why in a tooltip, and pointing at someone who shares lights their row.
            await Input.MoveTo(rows[3]); await Settle(1500);
            var tipShown = PresentationSource.CurrentSources.OfType<System.Windows.Interop.HwndSource>().Any(source => source.RootVisual is FrameworkElement root && root.IsVisible &&
                Descendants(root).OfType<TextBlock>().Any(text => text.Text == "Library sharing disabled") && !Descendants(root).OfType<MenuItem>().Any());
            check(tipShown, "pointing at someone who doesn't share shows why in a tooltip");
            await Input.MoveTo(rows[2]); await Settle(200);
            check(rows[2].IsHighlighted, "pointing at someone who shares lights their row");
            Save(menu, "3-menu-hover");
            // Escape closes the menu; a click elsewhere while it is open closes it and the next click works.
            await Input.Key(Input.Escape); await Settle(250);
            check(!menu.IsOpen, "Escape closes the menu");
            await Input.Click(button); await Settle(300);
            check(menu.IsOpen, "the picker opens again");
            var searchNav = Control<Button>("SearchNav");
            await Input.Click(searchNav); await Settle(300);
            check(!menu.IsOpen, "clicking another sidebar entry while the menu is open closes it");
            await Input.Click(searchNav); await Settle(300);
            check((string?)Field("currentPage") == "Library" && (bool)Field("librarySearch")!, "the next click on that entry works");
            Call("ShowPage", "Library");

            // Choosing someone with a real click shows their library and names it in the sidebar.
            await Input.Click(button); await Settle();
            rows = menu.Items.OfType<MenuItem>().ToArray();
            await Input.Click(rows[1]); await Settle();
            check(!menu.IsOpen, "choosing a library closes the menu");
            }
            check((string?)Field("browsedOwner") == "alex" && label.Text + Control<TextBlock>("LibraryPickerSuffix").Text == "Alex’s library" && Control<TextBlock>("LibraryPickerIcon").Foreground == (Brush)window.FindResource("Accent"),
                "choosing someone in the sidebar browses their library, and the sidebar names it in the accent");
            Save(rail, "4-rail-browsing");
            Call("LibraryPickerClick", button, new RoutedEventArgs()); await Settle();
            rows = ((ContextMenu)button.ContextMenu!).Items.OfType<MenuItem>().ToArray();
            check(((DockPanel)rows[1].Header).Children[0].Visibility == Visibility.Visible && ((DockPanel)rows[0].Header).Children[0].Visibility != Visibility.Visible,
                "the menu ticks the library shown now");
            Save(button.ContextMenu!, "5-menu-browsing");
            rows[2].RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent)); button.ContextMenu!.IsOpen = false;
            await Settle();
            label.Measure(new Size(double.PositiveInfinity, double.PositiveInfinity));
            var suffix = Control<TextBlock>("LibraryPickerSuffix");
            var chevronLeft = ((DockPanel)Control<FrameworkElement>("LibraryPickerText")).Children[0].TranslatePoint(new Point(), rail).X;
            check((string?)Field("browsedOwner") == "long" && label.DesiredSize.Width > label.ActualWidth && suffix.Text == "’s library" &&
                suffix.TranslatePoint(new Point(suffix.ActualWidth, 0), rail).X <= chevronLeft + 0.5,
                "a long name is shortened with an ellipsis, keeping “’s library” and the chevron in view");
            Save(rail, "6-rail-long-name");

            // Folded, the picker is an icon that names the library in its tooltip.
            Call("SetRailCollapsed", true); await Settle(700);
            check(Control<FrameworkElement>("LibraryPickerText").Visibility == Visibility.Collapsed && (string)button.ToolTip == "Library: Christopher-Alexander Montgomery’s library",
                "folded, the picker is an icon that names the library in its tooltip");
            iconX = Control<TextBlock>("LibraryPickerIcon").TranslatePoint(new Point(), rail).X; homeX = home.Children[0].TranslatePoint(new Point(), rail).X;
            check(Math.Abs(iconX - homeX) < 0.01, $"folded, the picker's icon stays in the column of icons ({iconX:F2} and {homeX:F2})");
            Save(rail, "7-rail-folded");
            Call("SetRailCollapsed", false); await Settle(700);

            // Back to the user's own library from the menu.
            Call("LibraryPickerClick", button, new RoutedEventArgs()); await Settle();
            ((ContextMenu)button.ContextMenu!).Items.OfType<MenuItem>().First().RaiseEvent(new RoutedEventArgs(MenuItem.ClickEvent)); button.ContextMenu!.IsOpen = false;
            await Settle();
            check(Field("browsedOwner") is null && label.Text == "My library", "My library returns to the user's own");

            // The Rooms page's switch for sharing is no longer tied to streaming.
            var saved = new SavedRoom("fixture-room", "Movie night", "https://rooms.example", "FIXTURE");
            var rooms = (ObservableCollection<SavedRoom>)Field("savedRooms")!; rooms.Add(saved);
            typeof(RoomClient).GetProperty("ServerAddress")!.SetValue(client, saved.Server);
            Call("ShowPage", "Rooms"); Control<ListBox>("SavedRoomsList").SelectedItem = saved; await Settle();
            var sharing = Control<CheckBox>("SavedRoomLibraryBrowsing");
            check(sharing.IsEnabled && sharing.IsChecked == false, "the Rooms page offers to share the user's library though they aren't streaming");
            var tile = Control<FrameworkElement>("SavedRoomHostControls");
            var switchBottom = sharing.TranslatePoint(new Point(0, sharing.ActualHeight), tile).Y;
            check(switchBottom <= tile.ActualHeight - 8, $"the sharing switch fits inside its tile ({switchBottom:F1} of {tile.ActualHeight:F1})");
            Save(Control<FrameworkElement>("RoomsPage"), "8-rooms-sharing-off");
            sharing.IsChecked = true; await Settle(300);
            check(store.Setting("room:" + saved.Server + ":FIXTURE:libraryBrowsing") == "true", "turning it on is remembered for the room");
            Save(Control<FrameworkElement>("RoomsPage"), "9-rooms-sharing-on");
            sharing.IsChecked = false;
            Console.WriteLine("Screenshots: " + shots);
        }
        finally
        {
            Input.Restore();
            typeof(MainWindow).GetField("room", flags)!.SetValue(window, null);
            Call("RefreshSharedLibrary");
            await client.DisposeAsync();
        }
    }
    static IEnumerable<DependencyObject> Descendants(DependencyObject node)
    {
        for (var i = 0; i < VisualTreeHelper.GetChildrenCount(node); i++)
        {
            var child = VisualTreeHelper.GetChild(node, i);
            yield return child;
            foreach (var deeper in Descendants(child)) yield return deeper;
        }
    }

    // Real mouse and keyboard input, as the user gives it. The pointer goes back where it was afterwards.
    static class Input
    {
        [System.Runtime.InteropServices.DllImport("user32.dll")] static extern bool SetCursorPos(int x, int y);
        [System.Runtime.InteropServices.DllImport("user32.dll")] static extern bool GetCursorPos(out Cursor point);
        public struct Cursor { public int X, Y; }
        [System.Runtime.InteropServices.DllImport("user32.dll")] static extern void mouse_event(uint flags, int dx, int dy, uint data, nint extra);
        [System.Runtime.InteropServices.DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, nint extra);
        [System.Runtime.InteropServices.DllImport("user32.dll")] static extern bool SetForegroundWindow(nint window);
        public const byte Down = 0x28, Escape = 0x1B;
        static Cursor? original;
        public static void Foreground(Window window)
        {
            if (original is null && GetCursorPos(out var point)) original = point;
            // A key press lets this process bring its window forward.
            keybd_event(0x12, 0, 0, 0); keybd_event(0x12, 0, 2, 0);
            SetForegroundWindow(new System.Windows.Interop.WindowInteropHelper(window).Handle); window.Activate();
        }
        public static async Task MoveTo(FrameworkElement element)
        {
            var middle = element.PointToScreen(new Point(element.ActualWidth / 2, element.ActualHeight / 2));
            SetCursorPos((int)middle.X - 3, (int)middle.Y); await Task.Delay(40);
            SetCursorPos((int)middle.X, (int)middle.Y); await Task.Delay(40);
        }
        public static async Task Click(FrameworkElement element)
        {
            await MoveTo(element);
            mouse_event(0x02, 0, 0, 0, 0); await Task.Delay(30); mouse_event(0x04, 0, 0, 0, 0); await Task.Delay(30);
        }
        public static async Task Key(byte key) { keybd_event(key, 0, 0, 0); await Task.Delay(20); keybd_event(key, 0, 2, 0); await Task.Delay(20); }
        [System.Runtime.InteropServices.DllImport("user32.dll")] static extern nint WindowFromPoint(Cursor point);
        [System.Runtime.InteropServices.DllImport("user32.dll", CharSet = System.Runtime.InteropServices.CharSet.Unicode)] static extern int GetWindowText(nint window, System.Text.StringBuilder text, int count);
        public static string WindowAt(Point at)
        {
            var handle = WindowFromPoint(new Cursor { X = (int)at.X, Y = (int)at.Y });
            var text = new System.Text.StringBuilder(256); GetWindowText(handle, text, 256);
            return $"{handle} \"{text}\"";
        }
        public static bool Available => GetCursorPos(out _);
        public static void Restore() { if (original is { } point) SetCursorPos(point.X, point.Y); original = null; }
    }
}
