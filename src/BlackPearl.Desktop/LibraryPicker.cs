using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Controls.Primitives;
using System.Windows.Media;

namespace BlackPearl.Desktop;

// In a room, the sidebar chooses whose library Home, Search and Library show: this app's own, or that of anyone in the
// room who shares theirs. Its menu lists everyone in the room. Those who share come first; those who don't are greyed out
// below them with the reason, so it is clear who could turn sharing on.
public partial class MainWindow
{
    private sealed record LibraryChoice(string Peer, string Name, string? Note, bool Available);
    private ContextMenu? libraryPickerMenu;
    private LibraryChoice[] shownLibraryChoices = [];

    private LibraryChoice[] LibraryChoices()
    {
        if (room is not { IsConnected: true, Identity: { } me } client) return [];
        return (client.Snapshot?.People ?? []).Where(person => person.Approved && person.Id != me.Peer).Select(person =>
        {
            var info = client.LibraryOf(person.Id);
            var (available, note) = !client.IsLinked(person.Id) ? (false, "Connecting…")
                : info is null ? (false, "Library sharing needs a BlackPearl update")
                : !info.Browsing ? (false, "Library sharing disabled")
                : info.Activity is { } browsing && browsing.Peer != me.Peer ? (true, browsing.Name + " is browsing it now")
                : (true, (string?)null);
            return new LibraryChoice(person.Id, person.Name, note, available);
        }).OrderBy(choice => choice.Available ? 0 : 1).ThenBy(choice => choice.Name, StringComparer.CurrentCultureIgnoreCase).ThenBy(choice => choice.Peer, StringComparer.Ordinal).ToArray();
    }

    private void RefreshLibraryPicker()
    {
        if (LibraryPickerButton is null) return;
        var inRoom = room is { IsConnected: true, Identity: not null };
        LibraryPickerButton.Visibility = inRoom ? Visibility.Visible : Visibility.Collapsed;
        if (!inRoom) { libraryPickerMenu?.SetCurrentValue(ContextMenu.IsOpenProperty, false); return; }
        var label = GuestLibrary ? HostLibraryName : "My library";
        LibraryPickerLabel.Text = GuestLibrary ? LibraryOwnerName : label;
        LibraryPickerSuffix.Text = GuestLibrary ? "’s library" : "";
        // Someone else's library is marked in the accent, like a page that isn't this app's own.
        if (GuestLibrary) LibraryPickerIcon.SetResourceReference(TextBlock.ForegroundProperty, "Accent");
        else LibraryPickerIcon.ClearValue(TextBlock.ForegroundProperty);
        AutomationProperties.SetName(LibraryPickerButton, "Library: " + label);
        // Folded, the icon names the library in a tooltip, as the other entries name themselves.
        LibraryPickerButton.ToolTip = railCollapsed ? "Library: " + label : "Choose whose library to browse";
        if (libraryPickerMenu is { IsOpen: true } menu && !LibraryChoices().SequenceEqual(shownLibraryChoices)) FillLibraryPicker(menu);
    }

    private void LibraryPickerClick(object sender, RoutedEventArgs e)
    {
        if (room is not { IsConnected: true }) return;
        var menu = libraryPickerMenu ??= new ContextMenu { PlacementTarget = LibraryPickerButton, Placement = PlacementMode.Bottom };
        FillLibraryPicker(menu);
        LibraryPickerButton.ContextMenu = menu; menu.IsOpen = true;
    }

    private void FillLibraryPicker(ContextMenu menu)
    {
        menu.Items.Clear();
        var choices = shownLibraryChoices = LibraryChoices();
        MenuItem Entry(string name, string? note, bool current, bool available, Action choose)
        {
            var text = new StackPanel();
            text.Children.Add(new TextBlock { Text = name, FontWeight = current ? FontWeights.SemiBold : FontWeights.Normal, TextTrimming = TextTrimming.CharacterEllipsis, MaxWidth = 260 });
            if (note is not null)
            {
                var line = new TextBlock { Text = note, FontSize = 11.5, Margin = new Thickness(0, 2, 0, 0), TextTrimming = TextTrimming.CharacterEllipsis, MaxWidth = 260 };
                line.SetResourceReference(TextBlock.ForegroundProperty, "Muted");
                text.Children.Add(line);
            }
            var check = new TextBlock { Text = "", FontFamily = (FontFamily)FindResource("IconFont"), FontSize = 12, Margin = new Thickness(18, 0, 0, 0),
                VerticalAlignment = VerticalAlignment.Center, Visibility = current ? Visibility.Visible : Visibility.Hidden };
            check.SetResourceReference(TextBlock.ForegroundProperty, "Accent");
            var row = new DockPanel(); DockPanel.SetDock(check, Dock.Right); row.Children.Add(check); row.Children.Add(text);
            var item = new MenuItem { Header = row, IsEnabled = available };
            AutomationProperties.SetName(item, note is null ? name : name + ", " + note);
            // Greyed-out people say why on hover too, which a disabled item only does when asked.
            if (!available && note is not null) { item.ToolTip = note; ToolTipService.SetShowOnDisabled(item, true); }
            item.Click += (_, _) => choose();
            menu.Items.Add(item);
            return item;
        }
        Entry("My library", null, !GuestLibrary, true, () => ChooseLibrary(null));
        menu.Items.Add(new Separator());
        if (choices.Length == 0) Entry("Nobody else is here yet", "Their libraries are listed once they join", false, false, () => { });
        foreach (var choice in choices)
            Entry(choice.Name + "’s library", choice.Note, GuestLibrary && browsedOwner == choice.Peer, choice.Available, () => ChooseLibrary(choice.Peer));
    }

    private void ChooseLibrary(string? owner)
    {
        if (owner is null)
        {
            LeaveStreamerLibrary();
            if (currentPage is not ("Home" or "Library" or "Details")) LibraryNavClick(LibraryPickerButton, new RoutedEventArgs());
        }
        else BrowseLibraryOf(owner);
        RefreshLibraryPicker();
    }
}
