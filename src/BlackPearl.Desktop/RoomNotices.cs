using System.Windows;
using System.Windows.Automation;
using System.Windows.Automation.Peers;
using System.Windows.Controls;
using System.Windows.Documents;
using System.Windows.Media;
using System.Windows.Media.Animation;
using System.Windows.Shapes;
using System.Windows.Threading;
using BlackPearl.Core;

namespace BlackPearl.Desktop;

// Room messages show as small pills in the player's top-left corner: under the title while the bars show, in the
// title's place while they hide, and in the corner of picture in picture. Nothing covers the middle of the picture.
// A wait, such as someone buffering, stays until it ends; anything else fades on its own. Away from the player,
// messages that used to be toasts are toasts still.
public partial class MainWindow
{
    // Who the message is about (their initial in their colour), an icon, or a spinner for a wait.
    private readonly record struct RoomNoticeMark(string? Person = null, string? Glyph = null, bool Spinner = false, bool Warning = false, Brush? GlyphBrush = null);
    private sealed class RoomNotice(string key, Border pill)
    {
        public string Key { get; } = key;
        public Border Pill { get; } = pill;
        public DispatcherTimer? Timer { get; set; }
        public bool Persistent { get; set; }
    }
    private readonly List<RoomNotice> roomNotices = [];
    private const int MaxRoomNotices = 3;
    private static readonly SolidColorBrush noticeInk = QueueRowConverter.Frozen(0xF4, 0xF4, 0xF7), noticeMuted = QueueRowConverter.Frozen(0xA9, 0xAB, 0xB8),
        noticeAvatarInk = QueueRowConverter.Frozen(0x14, 0x12, 0x1F), noticeGlyphWell = Translucent(0x18), noticeWaiting = QueueRowConverter.Frozen(0xE0, 0xA8, 0x4A);
    private static SolidColorBrush Translucent(byte alpha) { var brush = new SolidColorBrush(Color.FromArgb(alpha, 0xFF, 0xFF, 0xFF)); brush.Freeze(); return brush; }

    private bool PlayerOnScreen => pictureInPicture || RoomPage.Visibility == Visibility.Visible;

    private void InitializeRoomNotices()
    {
        // The title's pill hides and shows with the dock.
        System.ComponentModel.DependencyPropertyDescriptor.FromProperty(VisibilityProperty, typeof(UIElement)).AddValueChanged(PlaybackControls, (_, _) => PlaceRoomNotices());
        RoomHeader.SizeChanged += (_, _) => PlaceRoomNotices();
        PlayerOverlay.SizeChanged += (_, _) => PlaceRoomNotices();
    }

    // A room message that is not about playback, such as voice or someone leaving. It is a pill while the player is on
    // screen and a toast elsewhere. The returned action takes this message away early; a newer one in its place stays.
    private Action RoomMessage(string key, string text, double seconds, RoomNoticeMark mark = default, bool flash = false)
    {
        if (!PlayerOnScreen) return InAppDialog.Toast(this, text, TimeSpan.FromSeconds(seconds));
        var pill = ShowRoomNotice(key, text, null, seconds, mark);
        if (flash) InAppDialog.FlashUntilActive(this);
        return () => { if (roomNotices.FirstOrDefault(n => n.Pill == pill) is { } shown) RemoveRoomNotice(shown); };
    }

    // Shows text under key, replacing whatever that key showed, in place. Seconds null keeps it until it is dismissed.
    private Border ShowRoomNotice(string key, string text, string? detail, double? seconds, RoomNoticeMark mark = default)
    {
        var notice = roomNotices.FirstOrDefault(n => n.Key == key);
        var pill = BuildRoomNoticePill(key, text, detail, mark);
        if (notice is null)
        {
            notice = new(key, pill);
            roomNotices.Insert(0, notice);
            RoomNotices.Children.Insert(0, pill);
            AnimateRoomNotice(pill, entering: true);
        }
        else
        {
            notice.Timer?.Stop();
            var index = RoomNotices.Children.IndexOf(notice.Pill);
            RoomNotices.Children.RemoveAt(index); RoomNotices.Children.Insert(index, pill);
            roomNotices[roomNotices.IndexOf(notice)] = notice = new(key, pill);
        }
        notice.Persistent = seconds is null;
        if (seconds is { } duration)
        {
            var timer = new DispatcherTimer { Interval = TimeSpan.FromSeconds(duration) };
            var shown = notice;
            timer.Tick += (_, _) => { timer.Stop(); if (roomNotices.Contains(shown)) RemoveRoomNotice(shown); };
            notice.Timer = timer; timer.Start();
        }
        // The oldest message that fades on its own makes room first; a wait stays while it lasts.
        while (roomNotices.Count > MaxRoomNotices && roomNotices.LastOrDefault(n => !n.Persistent) is { } oldest) RemoveRoomNotice(oldest);
        PlaceRoomNotices();
        if (UIElementAutomationPeer.CreatePeerForElement(pill) is { } peer) peer.RaiseAutomationEvent(AutomationEvents.LiveRegionChanged);
        return pill;
    }

    private void DismissRoomNotice(string key)
    {
        if (roomNotices.FirstOrDefault(n => n.Key == key) is { } notice) RemoveRoomNotice(notice);
    }
    private void ClearRoomNotices(Func<string, bool>? which = null)
    {
        foreach (var notice in roomNotices.Where(n => which?.Invoke(n.Key) ?? true).ToArray()) RemoveRoomNotice(notice, animate: false);
    }
    private void RemoveRoomNotice(RoomNotice notice, bool animate = true)
    {
        notice.Timer?.Stop();
        roomNotices.Remove(notice);
        var pill = notice.Pill;
        // Its key can show again while it fades; the new pill is a new element.
        pill.Tag = null;
        if (animate && SystemParameters.ClientAreaAnimation && pill.IsVisible) AnimateRoomNotice(pill, entering: false);
        else RoomNotices.Children.Remove(pill);
        // In picture in picture the next message shows in its place.
        if (pictureInPicture) PlaceRoomNotices();
    }

    private void AnimateRoomNotice(Border pill, bool entering)
    {
        if (!SystemParameters.ClientAreaAnimation) return;
        var shift = (TranslateTransform)pill.RenderTransform;
        var time = TimeSpan.FromMilliseconds(entering ? 220 : 180);
        IEasingFunction ease = new CubicEase { EasingMode = entering ? EasingMode.EaseOut : EasingMode.EaseIn };
        var fade = new DoubleAnimation(entering ? 0 : pill.Opacity, entering ? 1 : 0, time) { EasingFunction = ease };
        if (!entering) fade.Completed += (_, _) => RoomNotices.Children.Remove(pill);
        pill.BeginAnimation(OpacityProperty, fade);
        shift.BeginAnimation(TranslateTransform.YProperty, new DoubleAnimation(entering ? -6 : 0, entering ? 0 : -4, time) { EasingFunction = ease });
    }

    private Border BuildRoomNoticePill(string key, string text, string? detail, RoomNoticeMark mark)
    {
        var message = new TextBlock { TextWrapping = TextWrapping.Wrap, VerticalAlignment = VerticalAlignment.Center, FontSize = 12.5, Foreground = noticeInk, Margin = new Thickness(0, 3, 0, 3) };
        message.Inlines.Add(new Run(text) { FontWeight = FontWeights.SemiBold });
        if (!string.IsNullOrEmpty(detail)) message.Inlines.Add(new Run("  " + detail) { Foreground = noticeMuted });
        // The mark stays by the first line when a long message wraps; the padding centres it on that line.
        var row = new DockPanel();
        if (RoomNoticeMarkElement(mark) is { } badge) { badge.Margin = new Thickness(0, 0, 8, 0); badge.VerticalAlignment = VerticalAlignment.Top; DockPanel.SetDock(badge, Dock.Left); row.Children.Add(badge); }
        row.Children.Add(message);
        var marked = row.Children.Count > 1;
        var pill = new Border
        {
            Child = row, Tag = key, CornerRadius = new CornerRadius(15), BorderThickness = new Thickness(1), MinHeight = 30,
            Padding = new Thickness(marked ? 4 : 12, 4, 12, 4), Margin = new Thickness(0, 0, 0, 6), HorizontalAlignment = HorizontalAlignment.Left,
            RenderTransform = new TranslateTransform(), SnapsToDevicePixels = true,
        };
        pill.SetResourceReference(Border.BackgroundProperty, "GlassFill");
        pill.SetResourceReference(Border.BorderBrushProperty, "GlassEdge");
        TextElement.SetFontFamily(pill, new FontFamily("Segoe UI"));
        AutomationProperties.SetName(pill, string.IsNullOrEmpty(detail) ? text : text + " " + detail);
        AutomationProperties.SetLiveSetting(pill, AutomationLiveSetting.Polite);
        return pill;
    }

    private FrameworkElement? RoomNoticeMarkElement(RoomNoticeMark mark)
    {
        if (mark.Spinner) return RoomNoticeSpinner(mark.Warning ? noticeWaiting : null, 22, 12);
        if (mark.Person is { Length: > 0 } person)
        {
            var initial = new TextBlock { Text = Initials(person, 1), FontSize = 10.5, FontWeight = FontWeights.Bold, Foreground = noticeAvatarInk, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
            var tint = new SolidColorBrush(Hsl(TitleHue(person), .65, .74)); tint.Freeze();
            return new Border { Width = 22, Height = 22, CornerRadius = new CornerRadius(11), Background = tint, Child = initial };
        }
        if (mark.Glyph is { } glyph)
        {
            var icon = new TextBlock { Text = glyph, FontSize = 11, Foreground = mark.GlyphBrush ?? noticeInk, HorizontalAlignment = HorizontalAlignment.Center, VerticalAlignment = VerticalAlignment.Center };
            icon.SetResourceReference(TextBlock.FontFamilyProperty, "IconFont");
            return new Border { Width = 22, Height = 22, CornerRadius = new CornerRadius(11), Background = noticeGlyphWell, Child = icon };
        }
        return null;
    }

    // A quarter of a ring turning once a second, only while it is on screen: a forever animation keeps the app drawing
    // frames for as long as it runs, also once the spinner is hidden or gone (see the ProgressBar style in App.xaml).
    // It stands still when Windows' animations are off.
    private FrameworkElement RoomNoticeSpinner(Brush? brush, double size, double ring)
    {
        var radius = (ring - 2) / 2;
        var arc = new Path
        {
            Data = new PathGeometry([new PathFigure(new Point(ring / 2, 1), [new ArcSegment(new Point(ring - 1, ring / 2), new Size(radius, radius), 0, false, SweepDirection.Clockwise, true)], false)]),
            StrokeThickness = 2, StrokeStartLineCap = PenLineCap.Round, StrokeEndLineCap = PenLineCap.Round, Width = ring, Height = ring,
        };
        var track = new Ellipse { Width = ring, Height = ring, StrokeThickness = 2, Opacity = 0.25 };
        if (brush is null) { arc.SetResourceReference(Shape.StrokeProperty, "PlayerAccent"); track.SetResourceReference(Shape.StrokeProperty, "PlayerAccent"); }
        else { arc.Stroke = brush; track.Stroke = brush; }
        var turn = new RotateTransform(0, ring / 2, ring / 2);
        arc.RenderTransform = turn;
        var spinner = new Grid { Width = size, Height = size, IsHitTestVisible = false };
        spinner.IsVisibleChanged += (_, _) => turn.BeginAnimation(RotateTransform.AngleProperty, spinner.IsVisible && SystemParameters.ClientAreaAnimation
            ? new DoubleAnimation(0, 360, TimeSpan.FromSeconds(1)) { RepeatBehavior = RepeatBehavior.Forever } : null);
        spinner.Children.Add(track); spinner.Children.Add(arc);
        foreach (var part in spinner.Children.OfType<FrameworkElement>()) { part.HorizontalAlignment = HorizontalAlignment.Center; part.VerticalAlignment = VerticalAlignment.Center; }
        return spinner;
    }

    // While the room wants to play but waits, such as for someone to buffer, the play button turns a spinner in place of
    // its Pause glyph, and still pauses. A wait while the room is paused, such as loading a video, keeps Play.
    private FrameworkElement? playWaitSpinner;
    private bool ShowsPlayWait => shownPlaybackNotice is { Waiting: true } && WantsMediaPlayback;
    private void RefreshPlayButtonWait()
    {
        if (!ShowsPlayWait || shownPlaybackNotice is not { } wait)
        {
            if (playWaitSpinner is not null && PlayButton.Content == playWaitSpinner)
            {
                PlayButton.Content = WantsMediaPlayback ? "" : "";
                PlayButton.ToolTip = WantsMediaPlayback ? "Pause (Space)" : "Play (Space)";
            }
            return;
        }
        PlayButton.Content = playWaitSpinner ??= RoomNoticeSpinner(PlayButton.Foreground, 16, 12);
        PlayButton.ToolTip = wait.Text.Split(" · ")[0] + " · Pause (Space)";
    }

    // Under the title's pill while the bars show, in its place while they hide; the stack glides between the two.
    private void PlaceRoomNotices()
    {
        var bars = !pictureInPicture && PlaybackControls.Visibility == Visibility.Visible;
        var left = pictureInPicture ? 8 : RoomHeader.Padding.Left;
        var top = pictureInPicture ? 8 : bars ? RoomHeader.Padding.Top + RoomTitleChip.ActualHeight + 6 : RoomHeader.Padding.Top;
        // Picture in picture keeps its top-right corner for the button back to the player.
        var width = Math.Max(160, Math.Min(440, PlayerOverlay.ActualWidth - left - (pictureInPicture ? 52 : 16)));
        if (RoomNotices.MaxWidth != width) RoomNotices.MaxWidth = width;
        // Picture in picture is small, so it shows only the newest message.
        var first = true;
        foreach (var pill in RoomNotices.Children.OfType<Border>())
        {
            var shown = !pictureInPicture || first && pill.Tag is not null;
            pill.Visibility = shown ? Visibility.Visible : Visibility.Collapsed;
            if (pill.Tag is not null) first = false;
        }
        var before = RoomNotices.Margin;
        if (before.Left == left && before.Top == top) return;
        RoomNotices.Margin = new Thickness(left, top, 0, 0);
        if (!SystemParameters.ClientAreaAnimation || RoomNotices.Children.Count == 0 || !RoomNotices.IsVisible) return;
        var ease = new CubicEase { EasingMode = EasingMode.EaseOut };
        RoomNoticesShift.BeginAnimation(TranslateTransform.XProperty, new DoubleAnimation(before.Left - left, 0, TimeSpan.FromMilliseconds(200)) { EasingFunction = ease });
        RoomNoticesShift.BeginAnimation(TranslateTransform.YProperty, new DoubleAnimation(before.Top - top, 0, TimeSpan.FromMilliseconds(200)) { EasingFunction = ease });
    }

    // Why the room's video is not playing, as a pill: a wait stays with a spinner, anything else shows for a few
    // seconds. What this app did itself shows no pill; the title line still says it. Starting playback again after
    // someone else paused shows who did.
    private RoomPlaybackExplanation? shownPlaybackNotice;
    private PlaybackState? noticedPlayback;
    // Empty: the player shows nothing to watch, so nothing about playback shows either.
    private void RefreshPlaybackNotice(RoomSnapshot? snapshot, RoomPlaybackExplanation? explanation, bool empty = false)
    {
        var me = room?.Identity?.Peer;
        if (empty) explanation = null;
        if (snapshot?.Playback is { } playback)
        {
            if (!empty && RoomPlaybackStatus.Resumer(noticedPlayback, playback) is { } who && who.Peer != me)
                ShowRoomNotice("resumed", who.Name + (noticedPlayback?.Stop?.Reason == "loading" ? " started the video" : " resumed"), null, 3, new(Person: who.Name));
            noticedPlayback = playback;
        }
        else noticedPlayback = null;
        if (explanation == shownPlaybackNotice) return;
        shownPlaybackNotice = explanation;
        RefreshPlayButtonWait();
        if (explanation is null) { DismissRoomNotice("playback"); if (empty) DismissRoomNotice("resumed"); return; }
        // Someone pressing play ends the pause, so the two never show together.
        if (!explanation.Waiting) DismissRoomNotice("resumed");
        if (explanation.Waiting)
        {
            var parts = explanation.Text.Split(" · ", 2);
            var detail = parts.Length > 1 ? parts[1] switch { "Playback resumes automatically" => "Resumes on its own", var other => other } : null;
            ShowRoomNotice("playback", parts[0], detail, null, new(Spinner: true, Warning: explanation.Reason == "reconnecting"));
            return;
        }
        if (explanation.Peer is { } actor && actor == me) { DismissRoomNotice("playback"); return; }
        var name = explanation.Name is { Length: > 0 } named ? named : null;
        var (text, position) = explanation.Reason switch
        {
            "paused" when name is not null => (name + " paused", snapshot?.Playback?.PositionMs),
            "stopped" when name is not null => (name + " stopped the video", null),
            "stopped" => ("Video stopped", null),
            _ => (explanation.Text, (long?)null),
        };
        // Without a name, an icon says what happened: the video ended, is ready to play, or stopped or paused.
        var glyph = name is not null ? null : explanation.Reason switch { "ended" => "", "ready" => "", "stopped" => "", _ => "" };
        ShowRoomNotice("playback", text, position is { } at ? "at " + FormatTime(at) : null, 4, new(Person: name, Glyph: glyph));
    }
}
