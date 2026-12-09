using System.ComponentModel;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Text.Json;
using System.Windows;
using BlackPearl.Core;

namespace BlackPearl.Desktop;

// Subtitles from OpenSubtitles.com: the Search online entry in the player's Subtitles menu, the one on a video's page,
// and the account in Settings › Playback.
public partial class MainWindow
{
    private sealed record SubtitleAccount(string User = "", string Password = "", string Key = "");
    private const string SubtitleService = "OpenSubtitles";
    private SubtitleAccount subtitleAccount = new();
    private OpenSubtitlesAccount? subtitleAccountInfo;
    // One client for the session, so a sign-in is reused rather than repeated for every search.
    private OpenSubtitlesClient? subtitleClient;
    private bool subtitleSigningIn;

    private OpenSubtitlesClient SubtitleClient() => subtitleClient ??= new OpenSubtitlesClient(subtitleAccount.Key, subtitleAccount.User, subtitleAccount.Password);
    private static string OnlineSubtitlesFolder => Path.Combine(App.DataDirectory, "subtitles", "online");

    private void LoadOnlineSubtitleSettings()
    {
        try { subtitleAccount = JsonSerializer.Deserialize<SubtitleAccount>(MetadataCredential.LoadSecret(App.DataDirectory, SubtitleService)) ?? new(); }
        catch (Exception ex) when (ex is JsonException or Win32Exception or ArgumentException) { subtitleAccount = new(); }
        OnlineSubtitlesUser.Text = subtitleAccount.User;
        OnlineSubtitlesPassword.Password = subtitleAccount.Password;
        OnlineSubtitlesKey.Password = subtitleAccount.Key;
        ShowOnlineSubtitlesStatus();
    }

    private void ShowOnlineSubtitlesStatus(string? message = null)
    {
        var keyed = OpenSubtitlesCredentials.Resolve(subtitleAccount.Key) is not null;
        OnlineSubtitlesSignOut.Visibility = subtitleAccount.User.Length > 0 ? Visibility.Visible : Visibility.Collapsed;
        OnlineSubtitlesSave.Content = OnlineSubtitlesUser.Text.Trim().Length > 0 ? "Sign in" : "Save";
        OnlineSubtitlesStatus.Text = message
            ?? (!keyed ? "This build has no OpenSubtitles key. Add your own API key below to search and download."
            : subtitleAccountInfo is { } account ? $"Signed in as {account.User}. " + Allowance(account)
            : subtitleAccount.User.Length > 0 ? $"Signed in as {subtitleAccount.User}."
            : "Not signed in. Without an account, OpenSubtitles allows a few downloads a day.");
        OnlineSubtitlesKeyStatus.Text = subtitleAccount.Key.Length > 0 ? "Your own key is saved securely." : OpenSubtitlesCredentials.HasBundledKey ? "Using the bundled BlackPearl key." : "";
    }
    private static string Allowance(OpenSubtitlesAccount account) =>
        account.AllowedDownloads <= 0 ? "" : $"{account.AllowedDownloads} downloads a day" + (account.Remaining is { } left ? $", {left} left today." : ".");

    private void OnlineSubtitlesFieldChanged(object sender, RoutedEventArgs e)
    {
        if (OnlineSubtitlesSave is not null) OnlineSubtitlesSave.Content = OnlineSubtitlesUser.Text.Trim().Length > 0 ? "Sign in" : "Save";
    }

    // Saves the account and key, signing in first so a wrong password is never kept.
    private async void SaveOnlineSubtitles(object sender, RoutedEventArgs e)
    {
        if (subtitleSigningIn) return;
        var user = OnlineSubtitlesUser.Text.Trim();
        var password = OnlineSubtitlesPassword.Password;
        var key = OnlineSubtitlesKey.Password.Trim();
        if (key.Length > 0 && OpenSubtitlesCredentials.Normalize(key) is null) { ShowOnlineSubtitlesStatus("This isn't an OpenSubtitles API key. Paste only the key from opensubtitles.com/consumers."); return; }
        if (user.Length > 0 && password.Length == 0) { ShowOnlineSubtitlesStatus("Enter the password for " + user + "."); OnlineSubtitlesPassword.Focus(); return; }
        var account = new SubtitleAccount(user, user.Length > 0 ? password : "", key);
        OpenSubtitlesAccount? info = null;
        subtitleSigningIn = true; OnlineSubtitlesSave.IsEnabled = false;
        var client = new OpenSubtitlesClient(account.Key, account.User, account.Password);
        try
        {
            if (user.Length > 0)
            {
                ShowOnlineSubtitlesStatus("Signing in…");
                info = await client.SignInAsync(lifetime.Token);
            }
            MetadataCredential.SaveSecret(App.DataDirectory, SubtitleService, account == new SubtitleAccount() ? "" : JsonSerializer.Serialize(account));
            subtitleAccount = account; subtitleAccountInfo = info;
            subtitleClient?.Dispose(); subtitleClient = client; client = null;
            ShowOnlineSubtitlesStatus();
        }
        catch (OnlineSubtitlesException ex) { ShowOnlineSubtitlesStatus(ex.Message); }
        catch (OperationCanceledException) { }
        catch (Exception ex) when (ex is Win32Exception or ArgumentException) { ShowOnlineSubtitlesStatus("Couldn't save the OpenSubtitles account. " + ex.Message); }
        finally { client?.Dispose(); subtitleSigningIn = false; OnlineSubtitlesSave.IsEnabled = true; }
    }

    private void SignOutOnlineSubtitles(object sender, RoutedEventArgs e)
    {
        var account = subtitleAccount with { User = "", Password = "" };
        try { MetadataCredential.SaveSecret(App.DataDirectory, SubtitleService, account == new SubtitleAccount() ? "" : JsonSerializer.Serialize(account)); }
        catch (Exception ex) when (ex is Win32Exception or ArgumentException) { ShowOnlineSubtitlesStatus("Couldn't sign out. " + ex.Message); return; }
        subtitleAccount = account; subtitleAccountInfo = null;
        subtitleClient?.Dispose(); subtitleClient = null;
        OnlineSubtitlesUser.Text = ""; OnlineSubtitlesPassword.Password = "";
        ShowOnlineSubtitlesStatus();
    }

    private void OpenOpenSubtitlesPage(object sender, System.Windows.Navigation.RequestNavigateEventArgs e)
    {
        if (e.Uri.AbsoluteUri is "https://www.opensubtitles.com/" or "https://www.opensubtitles.com/en/users/sign_up" or "https://www.opensubtitles.com/en/consumers")
            Process.Start(new ProcessStartInfo(e.Uri.AbsoluteUri) { UseShellExecute = true });
        e.Handled = true;
    }

    // The user's subtitle languages, in their order: the default list, then those their exceptions add.
    private IReadOnlyList<string> OnlineSubtitleLanguages()
    {
        var languages = subtitleLanguages.Concat(subtitleLanguageRules.SelectMany(rule => rule.Languages)).Where(code => code != "off").Distinct().ToList();
        if (languages.Count == 0) languages.Add(TrackLanguages.Normalize(CultureInfo.CurrentUICulture.Name) ?? "en");
        return languages;
    }

    private (string Path, bool BesideVideo, string? Allowance)? FindSubtitlesOnline(MediaItem item)
    {
        var dialog = new SubtitleSearchDialog(this, PlaybackTitle(item), SubtitleSearch.For(item, OnlineSubtitleLanguages()), SubtitleClient, OnlineSubtitlesFolder);
        return dialog.ShowDialog() == true ? dialog.Saved : null;
    }
    private static string SavedNote((string Path, bool BesideVideo, string? Allowance) saved) =>
        (saved.BesideVideo ? $"Saved as {Path.GetFileName(saved.Path)} beside the video." : "The video's folder can't be written, so the subtitles are kept in BlackPearl's folder.")
        + (saved.Allowance is { } allowance ? " " + allowance : "");

    // The player's Subtitles menu: find subtitles for what is playing and switch to them.
    private void SearchSubtitlesOnline(object sender, RoutedEventArgs e)
    {
        if (player is null || !ready || room?.Identity?.Host == false || playingItem is not { } item) return;
        ClosePlayerMenus();
        if (!File.Exists(item.Path)) { SetStatus("This video's file is unavailable, so subtitles can't be saved beside it."); return; }
        var generation = loadGeneration;
        var found = FindSubtitlesOnline(item);
        ReturnKeysToPlayer();
        if (found is not { } saved) return;
        ForgetFileTracks(item.Path);
        // The video changed while the dialog was open: the file is saved and plays with it next time.
        if (generation != loadGeneration || player is null || !ready) { SetStatus(SavedNote(saved)); return; }
        if (LoadSubtitleFile(saved.Path)) SetStatus((room is not null ? "Sharing the subtitles with the room. " : "Subtitles switched on. ") + SavedNote(saved));
    }

    // A video's page: find subtitles for it without playing it. When it is the video playing here, they switch on too.
    private void FindDetailSubtitles(object sender, RoutedEventArgs e)
    {
        if (selected is not { } item || !item.Available || !File.Exists(item.Path)) return;
        if (FindSubtitlesOnline(item) is not { } saved) return;
        ForgetFileTracks(item.Path);
        RefreshDetailTracks();
        var playingHere = player is not null && ready && room?.Identity?.Host != false && playingItem?.Path is { } playing &&
            string.Equals(Path.GetFullPath(playing), Path.GetFullPath(item.Path), StringComparison.OrdinalIgnoreCase);
        if (playingHere && LoadSubtitleFile(saved.Path)) { SetStatus("Subtitles switched on. " + SavedNote(saved)); return; }
        SetStatus(SavedNote(saved) + (saved.BesideVideo ? " They play with it from now on." : ""));
    }

    // A new subtitle file beside a video: its page and Search read the folder again.
    private void ForgetFileTracks(string videoPath)
    {
        if (LibraryStore.TrackLanguageFile(videoPath) is { } fileKey) fileTracks.Remove(fileKey);
        if (searchLanguages.ContainsKey(videoPath)) IndexLanguages();
    }
}
