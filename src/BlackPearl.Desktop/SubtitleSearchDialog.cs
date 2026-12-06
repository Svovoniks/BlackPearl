using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Automation;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Markup;
using BlackPearl.Core;

namespace BlackPearl.Desktop;

// Finds subtitles for one video on OpenSubtitles.com, in the user's subtitle languages, and saves the one picked beside
// the video. The caller loads the saved file into the player, or shares it with the room.
internal sealed class SubtitleSearchDialog : InAppDialog
{
    internal sealed record LanguageChoice(string Name, string[] Codes);
    internal sealed record Row(OnlineSubtitle Subtitle, string Language, string Release, string Detail, bool MatchesFile);

    private readonly SubtitleSearch search;
    private readonly Func<OpenSubtitlesClient> client;
    private readonly string fallback;
    private readonly TextBox query;
    private readonly ComboBox language;
    private readonly ListBox results;
    private readonly TextBlock status, emptyTitle, emptyDetail;
    private readonly FrameworkElement empty;
    private readonly Button searchButton, download;
    private CancellationTokenSource? pending;
    private bool busy, closed;

    // The saved file, whether it is beside the video, and what OpenSubtitles said about the day's downloads.
    internal (string Path, bool BesideVideo, string? Allowance)? Saved { get; private set; }

    internal SubtitleSearchDialog(Window owner, string heading, SubtitleSearch search, Func<OpenSubtitlesClient> client, string fallback)
    {
        Owner = owner; Title = "Subtitles online · " + heading; Width = 780; Height = 620;
        this.search = search; this.client = client; this.fallback = fallback;
        var root = new DockPanel();

        var header = new StackPanel(); DockPanel.SetDock(header, Dock.Top); root.Children.Add(header);
        var context = Muted($"{OnlineSubtitles.Attribution}, saved beside {Path.GetFileName(search.FilePath)}", 12.5);
        context.Margin = new Thickness(0, -6, 0, 14); context.TextTrimming = TextTrimming.CharacterEllipsis; context.TextWrapping = TextWrapping.NoWrap;
        context.ToolTip = search.FilePath; header.Children.Add(context);
        var row = new Grid(); header.Children.Add(row);
        foreach (var width in new[] { new GridLength(1, GridUnitType.Star), new GridLength(250), GridLength.Auto }) row.ColumnDefinitions.Add(new() { Width = width });
        query = new TextBox { Text = search.DefaultQuery, Margin = new Thickness(0, 0, 10, 0), MinHeight = 40 };
        var languages = Languages(search.Languages);
        language = new ComboBox { ItemsSource = languages, DisplayMemberPath = nameof(LanguageChoice.Name), SelectedIndex = 0, Margin = new Thickness(0, 0, 10, 0), MinWidth = 0,
            IsTextSearchEnabled = true };
        TextSearch.SetTextPath(language, nameof(LanguageChoice.Name));
        language.ToolTip = "The first choice is your subtitle languages from Settings › Playback";
        Grid.SetColumn(language, 1);
        searchButton = new Button { Content = Labelled("", "Search"), Margin = new Thickness(0) }; Grid.SetColumn(searchButton, 2);
        row.Children.Add(query); row.Children.Add(language); row.Children.Add(searchButton);

        var footer = new DockPanel { Margin = new Thickness(0, 16, 0, 0) }; DockPanel.SetDock(footer, Dock.Bottom); root.Children.Add(footer);
        var buttons = new StackPanel { Orientation = Orientation.Horizontal }; DockPanel.SetDock(buttons, Dock.Right); footer.Children.Add(buttons);
        buttons.Children.Add(new Button { Content = "Cancel", IsCancel = true, Margin = new Thickness(0) });
        download = new Button { Content = Labelled("", "Download and use"), IsEnabled = false, MinWidth = 170 };
        download.SetResourceReference(StyleProperty, "Primary"); download.Margin = new Thickness(8, 0, 0, 0); buttons.Children.Add(download);
        status = Muted("", 12.5); status.Margin = new Thickness(0, 0, 16, 0); status.MaxHeight = 40; status.TextTrimming = TextTrimming.CharacterEllipsis;
        AutomationProperties.SetLiveSetting(status, AutomationLiveSetting.Polite); footer.Children.Add(status);

        var listArea = new Grid { Margin = new Thickness(0, 18, 0, 0) }; root.Children.Add(listArea);
        results = new ListBox { SelectionMode = SelectionMode.Single, HorizontalContentAlignment = HorizontalAlignment.Stretch, ItemTemplate = (DataTemplate)XamlReader.Parse(RowTemplate) };
        VirtualizingPanel.SetIsVirtualizing(results, true); VirtualizingPanel.SetVirtualizationMode(results, VirtualizationMode.Recycling);
        ScrollViewer.SetHorizontalScrollBarVisibility(results, ScrollBarVisibility.Disabled);
        listArea.Children.Add(results);
        var emptyPanel = new StackPanel { VerticalAlignment = VerticalAlignment.Center, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(24) };
        var emptyIcon = new TextBlock { Text = "", FontSize = 26, HorizontalAlignment = HorizontalAlignment.Center, Margin = new Thickness(0, 0, 0, 12) };
        emptyIcon.SetResourceReference(StyleProperty, "Icon"); emptyIcon.FontSize = 26; emptyIcon.SetResourceReference(TextBlock.ForegroundProperty, "Accent"); emptyPanel.Children.Add(emptyIcon);
        emptyTitle = new TextBlock { FontWeight = FontWeights.SemiBold, FontSize = 15, TextAlignment = TextAlignment.Center, TextWrapping = TextWrapping.Wrap }; emptyPanel.Children.Add(emptyTitle);
        emptyDetail = Muted("", 12.5); emptyDetail.TextAlignment = TextAlignment.Center; emptyDetail.MaxWidth = 380; emptyDetail.Margin = new Thickness(0, 6, 0, 0); emptyPanel.Children.Add(emptyDetail);
        listArea.Children.Add(empty = emptyPanel);
        Content = root;

        NameScope.SetNameScope(this, new NameScope());
        foreach (var (name, control, label) in new (string, FrameworkElement, string)[] {
            ("SubtitleQuery", query, "Subtitle search"), ("SubtitleLanguage", language, "Subtitle language"), ("SubtitleSearchButton", searchButton, "Search OpenSubtitles"),
            ("SubtitleResults", results, "Subtitles found"), ("SubtitleDownload", download, "Download and use the selected subtitles"), ("SubtitleStatus", status, "Subtitle search status") })
        { RegisterName(name, control); AutomationProperties.SetName(control, label); }

        searchButton.Click += async (_, _) => await Search();
        query.KeyDown += async (_, e) => { if (e.Key == Key.Enter) { e.Handled = true; await Search(); } };
        language.SelectionChanged += async (_, _) => { if (IsLoaded) await Search(); };
        results.SelectionChanged += (_, _) => download.IsEnabled = !busy && results.SelectedItem is Row;
        results.MouseDoubleClick += async (_, e) =>
        {
            if (ItemsControl.ContainerFromElement(results, (DependencyObject)e.OriginalSource) is ListBoxItem { DataContext: Row }) { e.Handled = true; await Download(); }
        };
        results.KeyDown += async (_, e) => { if (e.Key == Key.Enter && results.SelectedItem is Row) { e.Handled = true; await Download(); } };
        download.Click += async (_, _) => await Download();
        Closed += (_, _) => { closed = true; pending?.Cancel(); };
        Loaded += async (_, _) => { query.Focus(); query.SelectAll(); await Search(); };
        ShowEmpty("Searching OpenSubtitles…", "");
    }

    // The user's subtitle languages together first, then each language on its own.
    internal static LanguageChoice[] Languages(IReadOnlyList<string> preferred)
    {
        var mine = preferred.Where(code => code != "off").Distinct().ToArray();
        var each = LanguagePriorityPicker.AudioOptions.Select(option => new LanguageChoice(option.Name, [option.Code]));
        return mine.Length == 0 ? each.ToArray()
            : each.Prepend(new LanguageChoice(string.Join(", ", mine.Select(LanguageName)), mine)).ToArray();
    }
    private static string LanguageName(string code)
    {
        try { return CultureInfo.GetCultureInfo(code).EnglishName; }
        catch (CultureNotFoundException) { return code; }
    }

    private async Task Search()
    {
        if (closed || busy) return;
        pending?.Cancel();
        using var cancellation = pending = new CancellationTokenSource();
        var codes = (language.SelectedItem as LanguageChoice)?.Codes ?? [];
        var text = query.Text.Trim();
        // The search box starts with the video's name; while it says that, the video is found by its identity and file.
        var request = search with { Languages = codes, Query = text.Length == 0 || text == search.DefaultQuery ? null : text };
        results.ItemsSource = null; download.IsEnabled = false; status.Text = "";
        ShowEmpty("Searching OpenSubtitles…", "");
        try
        {
            var found = await client().SearchAsync(request, cancellation.Token);
            if (cancellation.IsCancellationRequested || closed) return;
            var rows = found.Select(Describe).ToArray();
            results.ItemsSource = rows;
            if (rows.Length > 0)
            {
                empty.Visibility = Visibility.Collapsed;
                results.SelectedIndex = 0;
                var matching = rows.Count(row => row.MatchesFile);
                status.Text = $"{rows.Length} found" + (matching > 0 ? $" · {matching} made for this file" : "");
            }
            else ShowEmpty("No subtitles found", request.Query is null
                ? $"OpenSubtitles has nothing in {Choice()} for this video. Try another language, or change the search to the title as OpenSubtitles knows it."
                : $"Nothing in {Choice()} matches “{text}”. Try fewer words, or another language.");
        }
        catch (OperationCanceledException) { }
        catch (OnlineSubtitlesException ex) { if (!cancellation.IsCancellationRequested) ShowEmpty("Couldn't search OpenSubtitles", ex.Message); }
        finally { if (pending == cancellation) pending = null; }
    }
    private string Choice() => language.SelectedItem is LanguageChoice { Codes.Length: 1 } choice ? choice.Name : "your languages";

    private async Task Download()
    {
        if (busy || closed || results.SelectedItem is not Row row || search.FilePath is not { } video) return;
        busy = true; download.IsEnabled = searchButton.IsEnabled = query.IsEnabled = language.IsEnabled = false;
        status.Text = "Downloading…";
        pending?.Cancel();
        using var cancellation = pending = new CancellationTokenSource();
        try
        {
            var file = await client().DownloadAsync(row.Subtitle, cancellation.Token);
            var (path, beside) = await Task.Run(() => OnlineSubtitles.Save(video, row.Subtitle, file, fallback), cancellation.Token);
            if (closed) return;
            Saved = (path, beside, file.Remaining is { } left ? $"{left} OpenSubtitles download{(left == 1 ? "" : "s")} left today." : null);
            DialogResult = true;
        }
        catch (OperationCanceledException) { }
        catch (Exception ex) when (ex is OnlineSubtitlesException or IOException or UnauthorizedAccessException)
        {
            if (!closed) status.Text = ex.Message;
        }
        finally
        {
            if (pending == cancellation) pending = null;
            busy = false;
            if (!closed) { searchButton.IsEnabled = query.IsEnabled = language.IsEnabled = true; download.IsEnabled = results.SelectedItem is Row; }
        }
    }

    private static Row Describe(OnlineSubtitle subtitle)
    {
        var notes = new List<string>();
        if (subtitle.MatchesFile) notes.Add("Made for this file");
        if (subtitle.ForcedOnly) notes.Add("Foreign parts only");
        if (subtitle.HearingImpaired) notes.Add("For the hard of hearing");
        if (subtitle.MachineTranslated) notes.Add("Machine translated");
        if (subtitle.Trusted) notes.Add("Trusted uploader");
        notes.Add(subtitle.Downloads.ToString("N0", CultureInfo.CurrentCulture) + (subtitle.Downloads == 1 ? " download" : " downloads"));
        if (subtitle.Fps is { } fps) notes.Add(fps.ToString("0.###", CultureInfo.CurrentCulture) + " fps");
        if (subtitle.Uploaded is { } uploaded) notes.Add(uploaded.Year.ToString(CultureInfo.InvariantCulture));
        var name = LanguageName(subtitle.Variant.Contains('-') ? subtitle.Variant : subtitle.Language);
        return new Row(subtitle, name, subtitle.Release.Length > 0 ? subtitle.Release : subtitle.Feature ?? "Untitled", string.Join(" · ", notes), subtitle.MatchesFile);
    }

    private void ShowEmpty(string title, string detail)
    {
        emptyTitle.Text = title; emptyDetail.Text = detail;
        emptyDetail.Visibility = detail.Length == 0 ? Visibility.Collapsed : Visibility.Visible;
        empty.Visibility = Visibility.Visible;
    }
    private static TextBlock Muted(string text, double size)
    {
        var block = new TextBlock { Text = text, FontSize = size, TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center };
        block.SetResourceReference(TextBlock.ForegroundProperty, "Muted"); return block;
    }
    private static StackPanel Labelled(string glyph, string text)
    {
        var panel = new StackPanel { Orientation = Orientation.Horizontal };
        var icon = new TextBlock { Text = glyph }; icon.SetResourceReference(StyleProperty, "Icon"); icon.FontSize = 13; icon.Margin = new Thickness(0, 0, 8, 0);
        panel.Children.Add(icon); panel.Children.Add(new TextBlock { Text = text, VerticalAlignment = VerticalAlignment.Center }); return panel;
    }

    // A result: its language, the release it was made for, and what else is known about it. Subtitles made for this very
    // file carry the accent.
    private const string RowTemplate = """
        <DataTemplate xmlns="http://schemas.microsoft.com/winfx/2006/xaml/presentation" xmlns:x="http://schemas.microsoft.com/winfx/2006/xaml">
         <Grid AutomationProperties.Name="{Binding Release}">
          <Grid.ColumnDefinitions><ColumnDefinition Width="Auto"/><ColumnDefinition Width="*"/></Grid.ColumnDefinitions>
          <Border x:Name="Tag" Background="{DynamicResource Elevated}" CornerRadius="10" Padding="9,3" Margin="2,1,12,0" MinWidth="76" VerticalAlignment="Top">
           <TextBlock x:Name="TagText" Text="{Binding Language}" FontSize="11.5" FontWeight="SemiBold" Foreground="{DynamicResource Muted}" HorizontalAlignment="Center" TextTrimming="CharacterEllipsis" MaxWidth="120"/>
          </Border>
          <StackPanel Grid.Column="1" VerticalAlignment="Center">
           <TextBlock Text="{Binding Release}" TextWrapping="Wrap" FontSize="13.5"/>
           <TextBlock Text="{Binding Detail}" TextWrapping="Wrap" FontSize="12" Foreground="{DynamicResource Muted}" Margin="0,2,0,0"/>
          </StackPanel>
         </Grid>
         <DataTemplate.Triggers>
          <DataTrigger Binding="{Binding MatchesFile}" Value="True">
           <Setter TargetName="Tag" Property="Background" Value="{DynamicResource AccentSoft}"/><Setter TargetName="TagText" Property="Foreground" Value="{DynamicResource Accent}"/>
          </DataTrigger>
         </DataTemplate.Triggers>
        </DataTemplate>
        """;
}
