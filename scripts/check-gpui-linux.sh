#!/usr/bin/env bash
# Exercise the real app and capture scaled renders without connecting to a
# desktop session, library, media server, metadata provider or room service.
set -euo pipefail
unset BLACKPEARL_SENTRY_DSN WATCHROOM_SENTRY_DSN BLACKPEARL_DIAGNOSTICS WATCHROOM_DIAGNOSTICS
cd "$(dirname "$0")/.."
project=src/BlackPearl.Gpui
if [[ ${1:-} != --on-display ]]; then
    for tool in cargo pwsh Xvfb xvfb-run xcompmgr xdotool xprop ffmpeg python3; do
        command -v "$tool" >/dev/null || { echo "Missing $tool" >&2; exit 1; }
    done
    cargo build --locked --manifest-path "$project/Cargo.toml"
    export GPUI_CHECK_DIR
    mkdir -p .tools
    GPUI_CHECK_DIR="$(mktemp -d "$PWD/.tools/gpui-check.XXXXXX")"
    echo "Scratch data and renders in $GPUI_CHECK_DIR"
    # Give the checks their own executable so -Stop cannot close a running
    # development window, even while testing the same build.
    cp -p "$project/target/debug/blackpearl" "$GPUI_CHECK_DIR/blackpearl"
    export XDG_SESSION_TYPE=x11
    unset WAYLAND_DISPLAY
    exec xvfb-run -a -s '-screen 0 2500x1800x24' bash "$0" --on-display
fi

: "${GPUI_CHECK_DIR:?Missing test directory}"
xcompmgr -n >"$GPUI_CHECK_DIR/compositor.log" 2>&1 &
compositor=$!
launch() {
    pwsh -NoProfile ./scripts/dev-launch.ps1 -Gpui -Exe "$GPUI_CHECK_DIR/blackpearl" -Data "$data" "$@" || return $?
    # The launcher runs in a separate process. It can observe a process
    # exit without seeing its exit code. Only clean shutdown clears this file.
    if [[ ${1:-} == -Stop ]] && compgen -G "$GPUI_CHECK_DIR/.blackpearl-*.ready" >/dev/null; then
        echo "The preview exited before playback shutdown finished." >&2
        return 1
    fi
}
finish() {
    launch -Stop
    kill "$compositor" 2>/dev/null || true
}
trap finish EXIT
scale() { awk -v x="$1" -v s="$GPUI_X11_SCALE_FACTOR" 'BEGIN{print int(x*s+0.5)}'; }
move() { xdotool mousemove --window "$wid" "$(scale "$1")" "$(scale "$2")"; }
click() { move "$@"; xdotool click 1; sleep 0.35; }
capture() {
    local name="$1"
    sleep 0.4
    local X Y WIDTH HEIGHT
    eval "$(xdotool getwindowgeometry --shell "$wid")"
    ffmpeg -y -loglevel error -f x11grab -draw_mouse "${2:-0}" -video_size "${WIDTH}x${HEIGHT}" \
        -i "$DISPLAY+$X,$Y" -frames:v 1 -threads 1 "$data/$name.png"
}
focus_app() {
    wid=$(xdotool search --onlyvisible --name '^BlackPearl$' | head -n1)
    xdotool windowfocus "$wid"
    sleep 0.6
}
# GUI executables can have no stderr on Windows. Check that the launcher
# includes a startup error from the app and consumes the diagnostic file.
data="$GPUI_CHECK_DIR/startup"
mkdir "$data"
if launch -Arguments --nonexistent-option >"$data/diagnostic.log" 2>&1; then
    echo "The preview accepted an invalid argument." >&2
    exit 1
fi
grep -q 'Usage: blackpearl' "$data/diagnostic.log" || { cat "$data/diagnostic.log"; exit 1; }
if compgen -G "$GPUI_CHECK_DIR/.blackpearl-*.failed" >/dev/null; then
    echo "The launcher left a startup error file behind." >&2
    exit 1
fi
for GPUI_X11_SCALE_FACTOR in 1 1.25 1.5 1.75; do
    export GPUI_X11_SCALE_FACTOR
    data="$GPUI_CHECK_DIR/$GPUI_X11_SCALE_FACTOR"
    mkdir "$data"
    launch
    focus_app
    capture welcome
    move 596 518; capture hover
    xdotool mousedown 1; capture pressed
    xdotool mouseup 1; sleep 0.35; capture folders
    click 74 92; capture home
    click 74 134; xdotool type Moon; capture search
    click 74 176; capture library
    click 741 540; capture invitation
    xdotool key Escape; sleep 0.35
    click 74 232; capture queues
    # Open the card while its hover animation is still running.
    click 335 205; capture create-queue
    xdotool key Escape; sleep 0.35
    click 74 271; capture rooms
    click 32 32; capture folded
    move 64 316; xdotool mousedown 1; move 64 134; sleep 0.25
    xdotool mouseup 1; capture dragged
    click 32 32; click 74 788; capture settings
    click 314 113; move 215 338; capture about
    click 480 72; capture downloads
    click 282 224; click 282 424; click 430 344; capture countdown
    click 590 72; capture profile
    # Add focuses the new audio picker. Escape from an option must return
    # focus to the picker, and a second Escape must leave Settings open.
    click 780 70; click 336 426
    xdotool key --delay 240 Return Tab Escape Escape Return
    sleep 0.3; xdotool type English; xdotool key Return; sleep 0.35
    xdotool windowsize "$wid" "$(scale 1280)" "$(scale 600)"
    sleep 0.35; click 336 528
    xdotool key Return; sleep 0.3; xdotool type French; xdotool key Return
    move 215 365; capture exceptions
    click 274 72
    xdotool windowsize "$wid" "$(scale 980)" "$(scale 600)"
    capture short
    launch -Stop
    python3 - "$data" <<'PY'
import hashlib, json, pathlib, sqlite3, struct, subprocess, sys
root = pathlib.Path(sys.argv[1])
rows = sqlite3.connect(root / 'library.db')
assert rows.execute("select value from settings where key='railCollapsed'").fetchone()==('false',)
prefs = json.loads(rows.execute("select value from settings where key='follow-settings'").fetchone()[0])
assert prefs['enabled'] and prefs['countdown'] and prefs['desktopIcon'], prefs
assert not rows.execute("select value from settings where key='gpui-follow-desktop'").fetchall()
rules = json.loads(rows.execute("select value from settings where key='subtitleLanguageRules'").fetchone()[0])
assert rules == [dict(audioLanguage=code, languages=[]) for code in ('en', 'fr')], rules
screens = list(root.glob('*.png'))
assert len(screens)==20
events = [json.loads(line) for line in (root / 'logs' / 'diagnostics.jsonl').read_text().splitlines()]
assert any(e["kind"] == "app.ready" for e in events)
assert all(str(root) not in json.dumps(e) for e in events)
# WPF paints the brand and page heading on the same 36 DIP baseline.
# Sample the letters without descenders. Fallback fonts and hinting can
# move the final row of ink one physical pixel either way.
scale = float(root.name)
# The bottom of the new row must be visible. Without BringIntoView its
# "Show subtitles in" label falls below the 600 DIP window's scroll area.
box = ':'.join(str(round(n*scale)) for n in (110, 19, 284, 536))
label = subprocess.check_output(['ffmpeg', '-loglevel', 'error', '-i', str(root / 'exceptions.png'),
                                 '-vf', 'crop='+box, '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'])
assert sum(min(label[i:i+3]) > 160 for i in range(0, len(label), 3)) > 100 * scale**2, root
screen = root / 'library.png'
width = struct.unpack('>I', screen.read_bytes()[16:20])[0]
rgb = subprocess.check_output(['ffmpeg', '-loglevel', 'error', '-i', str(screen),
                               '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'])
def ink_bottom(left, right):
    for y in reversed(range(round(49 * scale))):
        for x in range(round(left * scale), round(right * scale)):
            offset = 3 * (width * y + x)
            if min(rgb[offset:offset + 3]) > 155:
                return y + 1
    raise AssertionError(f'Missing header text in {screen}')
bottoms = (ink_bottom(90, 166), ink_bottom(237, 311))
assert all(abs(y - round(36 * scale)) <= 1 for y in bottoms), (screen, bottoms)
# The fallback serif must leave visible space before the rail divider.
brand_right = max(x for y in range(round(12*scale), round(42*scale))
                  for x in range(round(90*scale), round(211*scale))
                  if min(rgb[3*(width*y+x):3*(width*y+x+1)]) > 155)
assert brand_right < round(197*scale), (screen, brand_right)
# Below the icon, each empty state has just the heading and the action labels.
# Count painted lines at a common scale. The button rim peaks at 107 in
# grayscale and the former muted text reaches 163.
for name in ('welcome', 'library', 'rooms', 'queues'):
    gray = subprocess.check_output(['ffmpeg','-loglevel','error','-i',str(root/(name+'.png')),
        '-vf','scale=1280:850,format=gray','-f','rawvideo','-'])
    def ink(y):
        return max(gray[y*1280+240:y*1280+1050]) > 130
    if name in ('rooms', 'queues'):
        assert not any(ink(y) for y in range(52, 86)), (name, scale, 'extra introduction')
    if name != 'queues':
        rows = [y for y in range(420, 600) if ink(y)]
        lines = 1 + sum(b - a > 5 for a, b in zip(rows, rows[1:]))
        assert lines == 2, (name, scale, rows)
assert (root/'queues.png').read_bytes() != (root/'create-queue.png').read_bytes()
assert len({(root/(name+'.png')).read_bytes() for name in ('library','invitation','rooms')})==3
assert len({(root / (state+'.png')).read_bytes() for state in ['welcome','hover','pressed']})==3
assert len({hashlib.sha256(p.read_bytes()).digest() for p in screens}) >= 15, 'Some pages did not change'
PY
    # The live room fixture shows "Borrowed Light". A truncated title used
    # to inherit a 20 DIP line height that clipped the bottom of the g.
    data="$GPUI_CHECK_DIR/room-$GPUI_X11_SCALE_FACTOR"
    mkdir "$data"
    BLACKPEARL_GPUI_GUEST_FIXTURE=1 BLACKPEARL_GPUI_FOLLOW_FIXTURE=rate launch
    focus_app
    click 74 271; capture live
    launch -Stop
    python3 - "$data/live.png" <<'PY'
import subprocess, sys
gray = subprocess.check_output(['ffmpeg', '-loglevel', 'error', '-i', sys.argv[1],
    '-vf', 'scale=1280:850,format=gray,crop=300:48:410:166', '-f', 'rawvideo', '-'])
rows = [i // 300 for i, pixel in enumerate(gray) if pixel > 190]
assert rows and max(rows) - min(rows) + 1 >= 24, (sys.argv[1], 'clipped room title')
PY
done

# A square poster, a real tagged stream and a separate subtitle file exercise
# the film page. The hover box needs 8 DIP to the left of the poster and the
# backdrop gradient must not leave a bright row at fractional display scales.
for GPUI_X11_SCALE_FACTOR in 1 1.25 1.5 1.75; do
    export GPUI_X11_SCALE_FACTOR
    data="$GPUI_CHECK_DIR/detail-$GPUI_X11_SCALE_FACTOR"
    mkdir "$data"
    ffmpeg -v error -f lavfi -i 'color=c=teal:size=640x480:duration=2' \
        -f lavfi -i 'anullsrc=r=44100:cl=stereo' -shortest -c:v libx264 -c:a aac \
        -metadata:s:a:0 language=eng "$data/Harbour.mp4"
    printf '1\n00:00:00,100 --> 00:00:01,800\nBonjour !\n' >"$data/Harbour.fr.srt"
    python3 - "$data" <<'PY'
import json, pathlib, sqlite3, sys
root = pathlib.Path(sys.argv[1])
file = root / 'Harbour.mp4'
art = pathlib.Path('src/BlackPearl.Desktop/Assets/BlackPearl.png').resolve()
# A remapped legacy row may still have the previous copy's size.
assert file.stat().st_size != 10_000
item = dict(id='film', kind='Movie', title='Harbour 10', year=2009, matched=True,
            path=str(file), fileSize=10_000, poster=str(art),
            available=True, runtimeMinutes=2, fileRuntimeMinutes=2, overview='A small town on the coast.')
with sqlite3.connect(root / 'library.db') as db:
    db.execute('CREATE TABLE media(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, json TEXT NOT NULL)')
    db.execute('insert into media values(?,?,?)', ('film',str(file),json.dumps(item)))
PY
    launch
    focus_app
    click 74 176; click 326 311; sleep 1
    move 262 67; capture hover
    xdotool mousedown 1; capture pressed
    xdotool mouseup 1; move 222 380; capture movies
    click 326 311; move 222 380
    # The expander target covers the full header, including its empty end.
    # Test both, since the second header moves when the first opens.
    move 1030 518; capture file-hover
    click 1030 518; move 222 380; capture file-open
    click 1030 518
    click 1030 559; move 222 380; capture artwork-open
    click 1030 559; move 222 380
    xdotool windowsize "$wid" "$(scale 980)" "$(scale 600)"
    capture narrow
    launch -Stop
    python3 - "$data" "$GPUI_X11_SCALE_FACTOR" <<'PY'
import math, pathlib, sqlite3, subprocess, sys
root, scale = pathlib.Path(sys.argv[1]), float(sys.argv[2])
with sqlite3.connect(root / 'library.db') as db:
    assert db.execute("""select json_extract(json,'$.fileVideoWidth'),
        json_extract(json,'$.fileVideoHeight') from media""").fetchone() == (640,480)
def frame(name):
    return subprocess.check_output(['ffmpeg','-loglevel','error','-i',str(root/(name+'.png')),
                                    '-f','rawvideo','-pix_fmt','rgb24','-'])
def pixel(x, y, rgb=frame('hover')):
    i = 3 * (y * round(1280*scale) + round(x*scale))
    return rgb[i:i+3]
# The side of the rounded button must paint outside the content inset.
assert pixel(235,round(69*scale))[1] > pixel(230,round(69*scale))[1] + 15, root
# The white rim of the square artwork is lost with a cropped portrait frame.
assert min(pixel(552,round(281*scale))) > 150, root
# The detail poster has no inset highlight. Compare its top center to
# the otherwise empty margin above the shell artwork.
# GPUI snaps each edge separately, with half pixels rounded toward zero.
# At 125%, the top row is 137, and the margin adds 7 more pixels.
def snap(dip):
    return math.ceil(dip*scale - 0.5)
assert pixel(400,snap(110)) == pixel(400,snap(117)), root
# The 6 DIP top margin and Sitka Heading baseline are separate from the poster.
bottom = max(y for y in range(round(111*scale),round(174*scale))
             if any(pixel(x,y)[1] > 164 for x in range(618,724))) + 1
assert abs(bottom-(snap(110)+snap(6)+snap(38*0.882))) <= 1, (root,bottom)
# The two gradients meet 45% of the way down the 600 DIP background.
middle = int(270 * scale)
colors = [pixel(1090,y)[0] for y in range(middle-2,middle+2)]
assert max(colors)-min(colors) <= 2, (root,colors)
assert pixel(900,round(518*scale),frame('file-hover')) == bytes.fromhex('1e2420'), root
# Text below each expanded header and past the end of either collapsed label.
for name, top in [('file-open', 545), ('artwork-open', 595)]:
    opened = frame(name)
    assert any(pixel(x,y,opened)[1] > 150
               for y in range(round(top*scale), round((top+35)*scale))
               for x in range(420,620)), (root,name)
PY
done

# Browse a guest's copy of the synthetic catalog, with no network or peer.
# Opening details used to panic while building the Play in room button.
export BLACKPEARL_GPUI_GUEST_FIXTURE=1
for GPUI_X11_SCALE_FACTOR in 1 1.25 1.5 1.75; do
    export GPUI_X11_SCALE_FACTOR
    data="$GPUI_CHECK_DIR/guest-$GPUI_X11_SCALE_FACTOR"
    mkdir "$data"
    launch
    focus_app
    click 74 271; capture grid
    click 315 219; capture movie
    click 738 268; capture picker
    click 811 287; capture refusal
    click 738 268; click 805 333
    xdotool type alpha; capture create
    xdotool key Return; sleep 0.35
    xdotool key Escape; sleep 0.35
    click 515 219; capture series
    click 322 212; capture season
    click 359 210; capture episode
    click 745 266
    for level in episode season series; do xdotool key Escape; sleep 0.35; done
    xdotool key ctrl+f; sleep 0.35
    xdotool type moon; sleep 0.35; capture search
    xdotool key Escape; sleep 0.35
    click 265 74; capture home
    xdotool windowsize "$wid" "$(scale 980)" "$(scale 600)"
    capture short
    launch -Stop
    python3 - "$data" <<'PY'
import hashlib, pathlib, sqlite3, subprocess, sys
root = pathlib.Path(sys.argv[1])
db = sqlite3.connect(root / 'library.db')
assert db.execute('select count(*) from media').fetchone()==(0,)
assert not db.execute("select key from settings where key like 'position:%' or key like 'played:%' or key='queues'").fetchall()
assert len({hashlib.sha256(p.read_bytes()).digest() for p in root.glob('*.png')}) == 11
# Sample the painted artwork in the first four columns after normalizing DPI.
# The two matches for "moon" should replace the grid. Only one title resumes.
for state, expected in [('grid',4),('search',2),('home',1)]:
    rgb = subprocess.check_output(['ffmpeg','-loglevel','error','-i',str(root / (state+'.png')),
        '-vf','scale=1280:850,crop=1280:1:0:294','-f','rawvideo','-pix_fmt','rgb24','-'])
    samples = [rgb[x*3:x*3+3] for x in (330,515,710,900)]
    assert [max(pixel)>40 for pixel in samples] == [i < expected for i in range(4)], (state,samples)
PY
done
unset BLACKPEARL_GPUI_GUEST_FIXTURE

# The player's 30 DIP song title used to inherit the compact controls'
# line height. Check actual ink from ascenders through descenders.
for GPUI_X11_SCALE_FACTOR in 1 1.25 1.5 1.75; do
    export GPUI_X11_SCALE_FACTOR
    data="$GPUI_CHECK_DIR/music-$GPUI_X11_SCALE_FACTOR"
    mkdir "$data"
    song="$data/Jumping.flac"
    ffmpeg -v error -f lavfi -i anullsrc=r=48000:cl=stereo -t 30 \
        -metadata title=Jumping -metadata artist=Example -metadata album=Spring "$song"
    launch -Arguments "$song"
    focus_app
    move 128 400
    capture music
    launch -Stop
    python3 - "$data" "$GPUI_X11_SCALE_FACTOR" <<'PY'
import pathlib, subprocess, sys
root, scale = pathlib.Path(sys.argv[1]), float(sys.argv[2])
# Only the centered white title, below the cover and above the artist.
w, h = round(420 * scale), round(60 * scale)
crop = f'crop={w}:{h}:{round(430*scale)}:{round(500*scale)}'
rgb = subprocess.check_output(['ffmpeg', '-loglevel', 'error', '-i', str(root / 'music.png'),
                               '-vf', crop, '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'])
rows = [i // (3*w) for i in range(0, len(rgb), 3) if min(rgb[i:i+3]) > 180]
assert rows, f'Missing music title in {root}'
height = (max(rows) - min(rows) + 1) / scale
print('Music title ink height in DIP', height)
assert height >= 24, (root, height)
PY
done

# A real file with no audio, and two quick seeks while paused. A throttled
# position update used to leave SQLite one seek behind the visible frame.
export GPUI_X11_SCALE_FACTOR=1
data="$GPUI_CHECK_DIR/player"
mkdir "$data"
movie="$data/Local movie (2001).mp4"
ffmpeg -v error -f lavfi -i testsrc2=size=480x270:rate=24 -t 90 -c:v libx264 -preset ultrafast -crf 38 -an "$movie"
launch -Arguments "$movie"
focus_app
sleep 1
# The 16:9 picture leaves black bars in this 1280x850 window. Include the
# real cursor in the grabs so hiding just the controls cannot pass.
move 640 23; capture moving 1
sleep 0.6; capture cursor-idle 1
sleep 1.3; capture header-idle 1
move 198 811; sleep 2.7; capture play-hover 1
move 480 811; sleep 2.7; capture dock-gap 1
# The last painted row and the first pixel outside the bar.
move 480 833; sleep 2.7; capture dock-border 1
move 480 834; sleep 2.7; capture below-dock 1
move 1024 811; sleep 0.5; move 1023 710; sleep 2.7; capture volume-hover 1
python3 - "$data" <<'PY'
import pathlib, subprocess, sys
def pixels(name, crop='iw:56:0:0'):
    return subprocess.check_output(['ffmpeg', '-loglevel', 'error', '-i',
        str(pathlib.Path(sys.argv[1]) / (name+'.png')), '-vf', 'crop='+crop,
        '-f', 'rawvideo', '-pix_fmt', 'gray', '-'])
def header_cursor(name):
    return max(pixels(name, '60:56:620:0')) > 100
assert header_cursor('moving'), 'Missing cursor after motion'
assert not header_cursor('cursor-idle'), 'Idle cursor stayed over video'
assert max(pixels('cursor-idle')) > 100, 'Controls hid before their timeout'
assert max(pixels('header-idle')) < 10, 'Cursor or controls stayed over the empty title bar'
assert max(pixels('play-hover')) > 100, 'Controls disappeared over Play'
# Only the pointer draws bright pixels between the time and Audio.
assert max(pixels('dock-gap', '48:36:472:804')) > 100, 'Cursor disappeared inside the dock'
assert max(pixels('dock-gap')) > 100, 'Controls disappeared inside the dock'
assert max(pixels('dock-border', '48:22:472:828')) > 100, 'Cursor disappeared on the dock border'
assert max(pixels('dock-border')) > 100, 'Controls disappeared on the dock border'
assert max(pixels('below-dock', '48:22:472:828')) < 10, 'Cursor stayed below the dock'
assert max(pixels('below-dock')) < 10, 'Controls stayed below the dock'
assert max(pixels('volume-hover')) > 100, 'Controls disappeared over the volume slider'
PY
move 768 740
xdotool key space
sleep 0.6
xdotool key --delay 120 Right Right
capture paused
sleep 0.7
python3 - "$data" "$wid" <<'PY'
import os, sqlite3, pathlib, subprocess, sys, time
db = sqlite3.connect(pathlib.Path(sys.argv[1]) / 'library.db')
def position():
    return db.execute("select cast(value as integer) from settings where key like 'position:%'").fetchone()[0]
paused = position()
assert paused >= 20_000, paused
print('Player saved the position after both seeks', paused)
# Simulate a background scan holding the writer while the user changes
# volume. The latest adjustment must persist before the player closes.
db.execute('begin immediate')
subprocess.run(['xdotool', 'key', 'Up', 'Up'], check=True)
time.sleep(.55)
subprocess.run(['xdotool', 'key', 'Up'], check=True)
time.sleep(.75)
db.commit()
def volume():
    return db.execute("select value from settings where key='volume'").fetchone()
for _ in range(50):
    if volume() == ('95',):
        break
    time.sleep(.1)
assert volume() == ('95',), volume()
print('Player saved the latest volume after SQLite released the writer.')

# Resume under a write lock and hold it across the next five-second save.
# Check the picture itself. The audio clock can advance while GPUI hangs.
db.execute('begin immediate')
subprocess.run(['xdotool', 'key', 'space'], check=True)
time.sleep(6)
frames = subprocess.check_output([
    'ffmpeg', '-loglevel', 'error', '-f', 'x11grab', '-window_id', sys.argv[2],
    '-draw_mouse', '0', '-framerate', '4', '-i', os.environ['DISPLAY'],
    '-vf', 'crop=iw/2:ih/2', '-frames:v', '3', '-f', 'framemd5', '-'], timeout=10)
db.rollback()
pictures = {line.split(b',')[-1] for line in frames.splitlines() if not line.startswith(b'#')}
assert len(pictures) > 1, 'Picture froze while the library writer was busy'
for _ in range(50):
    if position() >= paused + 5000:
        break
    time.sleep(.1)
assert position() >= paused + 5000, 'Playback did not retry the missed checkpoint'
print('Picture kept advancing during a concurrent write and progress recovered.')
PY
# Xvfb has no window manager to carry out a resize, but a second grab
# must stay in PiP. Only a double-click on the video should restore it.
xdotool key i
pip=$(timeout 8s xdotool search --sync --onlyvisible --name 'Picture in picture')
xdotool windowfocus "$pip"
eval "$(xdotool getwindowgeometry --shell "$pip")"
for x in 11 "$((WIDTH - 11))"; do
    xdotool mousemove --window "$pip" "$x" "$((HEIGHT - 11))" click --repeat 2 --delay 100 1
    sleep 0.35
    xdotool getwindowgeometry "$pip" >/dev/null || { echo "A corner grab closed the miniplayer"; exit 1; }
done
xdotool mousemove --window "$pip" "$((WIDTH / 2))" "$((HEIGHT / 2))" click --repeat 2 --delay 100 1
sleep 0.6
if xdotool search --onlyvisible --name 'Picture in picture' >/dev/null; then
    echo "Double-clicking the video did not restore the full player"; exit 1
fi
launch -Stop

# Seek almost to the end, then release outside the window and leave the
# pointer there. The moving clip's red center must give way to the green
# photo only after the last frame hold.
data="$GPUI_CHECK_DIR/camera"
media="$GPUI_CHECK_DIR/roll"
mkdir "$data" "$media"
ffmpeg -v error -f lavfi -i testsrc2=size=480x270:rate=24 \
    -vf drawbox=x=210:y=105:w=60:h=60:color=red:t=fill -t 20 -c:v libx264 -preset ultrafast -an \
    -metadata location="+00.0000+000.0000/" "$media/01.mp4"
ffmpeg -v error -f lavfi -i color=lime:size=480x270 -frames:v 1 -threads 1 "$media/02-person.png"
ffmpeg -v error -f lavfi -i color=cyan:size=256x256 -frames:v 1 -threads 1 "$data/map.png"
python3 - "$data" "$media" <<'PY'
import json, pathlib, sqlite3, sys
root, media = map(pathlib.Path, sys.argv[1:])
with sqlite3.connect(root / 'library.db') as db:
    db.execute('CREATE TABLE media(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, json TEXT NOT NULL)')
    db.execute('CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)')
    db.execute("insert into settings values('folders',?)", (json.dumps([dict(path=str(media),kind='Camera')]),))
# Centre at a tile junction and include enough tiles to pan the larger map.
with sqlite3.connect(root / 'camera-map-tiles.db') as db:
    db.execute("CREATE TABLE tiles(id TEXT PRIMARY KEY, fetched INTEGER, etag TEXT, png BLOB)")
    tile = (root / 'map.png').read_bytes()
    for x in range(16382, 16386):
        for y in range(16382, 16386):
            db.execute("INSERT INTO tiles VALUES(?, strftime('%s','now'), NULL, ?)", (f'15/{x}/{y}.png', tile))
PY
keyboard="$GPUI_CHECK_DIR/keyboard"
mkdir "$keyboard"
printf '[Shortcuts]\nClear=Alt+Del\n' >"$keyboard/kdeglobals"
HTTPS_PROXY=http://127.0.0.1:1 XDG_CURRENT_DESKTOP=KDE XDG_CONFIG_HOME="$keyboard" XDG_CONFIG_DIRS="$keyboard" launch
focus_app
click 90 218
# Clear from the middle using the desktop shortcut, undo, then redo.
# Only "02" should reach filename search and open the photo.
xdotool key ctrl+f
xdotool type 'missing text'
xdotool key ctrl+Left alt+Delete ctrl+z ctrl+shift+z
xdotool type 02
# A desktop remapper can send two ordinary editing commands in quick
# succession. Deleting to the start must preserve the suffix at the caret.
xdotool key Home
xdotool type 'prefix '
xdotool key shift+Home BackSpace
sleep 0.4
click 330 218
capture photo-fit
xdotool key 1
capture photo-native
xdotool key 0 i
capture photo-info
click 1245 93 # closing the panel must leave Escape and Ctrl+F working
xdotool key Escape
# Without a downloaded model the checker still offers a correction. The
# typed query stays intact until a click and Undo restores it.
xdotool key ctrl+f ctrl+a
xdotool type persno
capture camera-typo
xdotool key Tab
capture camera-typo-tab
click 365 123
capture camera-corrected
xdotool key ctrl+z
capture camera-undo
xdotool key ctrl+a
# Only the highlighted completion should match 02-person.png. The
# alternate "personal" has no matches. Undo should restore the preview.
xdotool type pers
capture camera-prefix
click 456 124
capture camera-alternate
xdotool key ctrl+z
capture camera-restored
# Tab commits the preview, keeps focus in the field and is a single edit.
xdotool key Tab
capture camera-tab
xdotool key ctrl+z
capture camera-tab-undo
xdotool key Tab
xdotool type al
capture camera-tab-typing
xdotool key ctrl+a
xdotool type pers
sleep 0.4
click 365 124
capture camera-accepted
# KConfig replaces the file when saving. The new shortcut should restore
# the full roll for the slideshow without restarting BlackPearl.
printf '[Shortcuts]\nClear=Alt+Backspace\n' >"$keyboard/new"
mv "$keyboard/new" "$keyboard/kdeglobals"
sleep 0.35
xdotool key ctrl+f alt+BackSpace
sleep 0.4
# Focus stays in My Camera as the selected folder tile leaves the grid.
click 330 218
sleep 0.35
xdotool key ctrl+f
xdotool type pers
capture camera-in-folder
xdotool key Escape
sleep 0.4
# Browse wraps from the last photo to the video and back. Switching back
# to Zoom must keep the photo selected on the next wheel event.
click 530 218
click 800 28
move 490 400
xdotool click 5
sleep 0.6
capture wheel-video
xdotool click 4
capture wheel-photo
click 740 28
move 640 424
xdotool click 5
capture wheel-zoom
xdotool key Escape
sleep 0.4
# Inspect the video in the same panel and use the resized timeline.
click 330 218
sleep 0.8
click 1050 30
click 94 816
move 240 816
xdotool mousedown 1
move 480 816
xdotool mouseup 1
move 600 730
capture video-info
capture video-still
move 1160 380
xdotool click --repeat 10 5
sleep 0.3
move 600 730
move 640 730
capture video-map
click 1120 420
move 600 400
capture map-expanded
xdotool mousedown 1
move 655 430
sleep 0.2
move 710 460
xdotool mouseup 1
capture map-dragged
# Zoom into an uncached level while offline. Retry unmounts its own button.
# Right must still pan the map and Escape must return to the same file.
xdotool key 0 equal
sleep 0.8
click 330 708
sleep 0.5
xdotool key Right
capture map-retried
xdotool key Escape
capture map-closed
# Force the compact preview through its independent offline retry path.
python3 - "$data/camera-map-tiles.db" <<'PY'
import sqlite3, sys
with sqlite3.connect(sys.argv[1]) as db:
    db.execute('DELETE FROM tiles')
PY
xdotool key --delay 180 i i
sleep 0.5
move 1160 380
xdotool click --repeat 10 5
sleep 0.8
click 1130 448
sleep 0.6
xdotool key Right
capture preview-retried
xdotool key Left
sleep 0.8
# Starting a slideshow here should leave Info and restart playback.
click 948 28
sleep 0.6
move 640 28; capture moving 1
sleep 1; capture idle 1
move 1050 805; sleep 3; capture hover 1
move 900 763; sleep 0.2
xdotool mousedown 1
move 1240 763; sleep 0.2
move 1350 763
xdotool mouseup 1
sleep 0.5; capture hold
sleep 2.4; capture next
# Return from the photo. Let mpv reach the end with the button down,
# then scrub back to 16 seconds before releasing, first paused, then playing.
camera_drag_back() {
    move 900 763
    xdotool mousedown 1
    move 1247 763; sleep 1.4
    move 1060 763
    xdotool mouseup 1
}
xdotool key Left; sleep 0.8
xdotool key space
camera_drag_back
capture paused
sleep 0.75; capture still
xdotool key space; sleep 0.3
camera_drag_back
capture playing
sleep 0.75; capture later
sleep 4; capture advanced
launch -Stop

# Test the single viewer independently of slideshow playback. A portrait
# video has wide side bars. Neither zooming over a bar nor dragging to a
# pan limit should allow the picture to leave the viewport.
ffmpeg -v error -f lavfi -i color=red:size=270x480:rate=12 -t 30 -c:v mpeg4 -an "$media/03-upright.mp4"
ffmpeg -v error -f lavfi -i color=lime:size=1280x850 -frames:v 1 -threads 1 "$media/04-upright.png"
cp -p "$media/04-upright.png" "$media/05-details.png"
cp -p "$media/04-upright.png" "$media/06-details.png"
launch
focus_app
click 90 218
xdotool key ctrl+f
xdotool type upright
sleep 0.5
click 330 218
sleep 0.8
move 200 350
capture single-moving 1
sleep 3
capture single-idle 1
move 215 350
capture single-reveal
xdotool key space
move 1190 320
xdotool click --repeat 7 --delay 100 4
capture single-edge
xdotool key 0
sleep 0.4
move 640 424
xdotool click --repeat 7 --delay 100 4
for drag in 1 2; do
    move 110 315
    xdotool mousedown 1
    sleep 0.12
    move 1110 315
    sleep 0.12
    xdotool mouseup 1
    sleep 0.6
done
capture single-pan
xdotool key Right
move 640 420
sleep 3.5
capture single-photo-idle 1
move 600 400
capture single-photo-reveal
# Check shortcuts after a button has taken focus and the pointer goes idle.
click 640 816
move 640 420
sleep 3.2
xdotool key Right
sleep 0.8
capture single-after-zoom
click 800 28
move 640 420
sleep 3.2
xdotool key space
capture single-paused
sleep 3
capture single-after-browse
click 948 28
sleep 0.8
move 640 420
xdotool key Tab
sleep 3.2
capture slideshow-after-tab
xdotool key Escape
capture grid-after-idle
# These two files have identical details below their filenames. A short
# window forces scrolling even without any embedded camera metadata.
xdotool key ctrl+f ctrl+a
xdotool type details
sleep 0.5
click 330 218
xdotool windowsize "$wid" 900 480
xdotool key i
capture details-top
move 760 230
xdotool click --repeat 2 5
capture details-scrolled
xdotool key Right
capture details-next
# Xvfb has no window manager. Acknowledge the fullscreen request with the
# same X11 property the window manager sets, removing the focused caption.
click 831 28
xdotool key F11
xprop -id "$wid" -f _NET_WM_STATE 32a -set _NET_WM_STATE _NET_WM_STATE_FULLSCREEN
capture caption-full
xdotool key Right
capture caption-right
xdotool key Escape
capture caption-back
launch -Stop

python3 - "$data" <<'PY'
import pathlib, subprocess, sys
def pixels(name, crop):
    return subprocess.check_output(['ffmpeg', '-loglevel', 'error', '-i',
        str(pathlib.Path(sys.argv[1]) / (name+'.png')), '-vf', 'crop='+crop,
        '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'])
center = '2:2:640:424'
assert pixels('photo-fit', '2:2:180:424')[1] > 220, 'Search did not open the matching photo'
assert pixels('photo-native', center)[1] > 220, 'Lost the photo during zoom'
assert pixels('photo-native', '2:2:180:424')[1] < 30, '1:1 did not restore the small image'
assert pixels('photo-info', '2:2:180:424')[1] > 220, 'Fit did not restore the photo'
assert max(pixels('photo-info', '140:40:998:76')) > 180, 'Missing file info heading'
for name in ['camera-typo', 'camera-typo-tab', 'camera-undo', 'camera-alternate']:
    assert pixels(name, '2:2:330:243')[1] < 100, 'An unselected suggestion affected search'
for name in ['camera-prefix', 'camera-restored', 'camera-tab-undo', 'camera-in-folder']:
    assert pixels(name, '2:2:330:243')[1] > 220, 'No automatic filename match for the top completion'
    assert max(pixels(name, '74:20:250:114')) > 100, 'Missing completion row'
for name in ['camera-corrected', 'camera-accepted', 'camera-tab']:
    assert pixels(name, '2:2:330:186')[1] > 220, 'Suggestion did not commit and close the row'
assert pixels('camera-tab-typing', '2:2:330:243')[1] < 100, 'Typing after Tab did not update the query'
assert pixels('wheel-video', center)[0] > 220, 'Scroll down did not wrap to the video'
assert pixels('wheel-photo', center)[1] > 220, 'Scroll up did not return to the photo'
assert pixels('wheel-zoom', center)[1] > 220, 'Zoom changed the selected photo'
assert pixels('wheel-photo', '2:2:70:260')[1] > 220, 'Photo did not reset to fit after browsing'
assert pixels('wheel-zoom', '2:2:70:260')[1] < 30, 'Scroll down did not zoom out'
assert max(pixels('video-info', '140:40:998:76')) > 180, 'Missing video info heading'
assert pixels('video-info', '2:2:492:421')[0] > 220, 'Video does not fit beside Info'
assert pixels('video-info', '2:2:394:816')[1] > 140, 'Video seek missed the resized timeline'
assert pixels('video-info', '600:300:200:250') == pixels('video-still', '600:300:200:250'), 'Paused video resumed after seek'
for name in ['video-map', 'map-closed']:
    panel = pixels(name, '260:600:1000:124')
    colors = list(zip(panel[::3], panel[1::3], panel[2::3]))
    assert sum(r < 30 and g > 220 and b > 220 for r,g,b in colors) > 30000, 'Missing map tiles in Info'
    assert sum(r > 180 and g < 80 and b < 90 for r,g,b in colors) > 80, 'Missing location marker'
for name, x, y in [('map-expanded', 640, 434), ('map-dragged', 750, 494), ('map-retried', 544, 434)]:
    r, g, b = pixels(name, f'2:2:{x}:{y}')[:3]
    assert r > 200 and g < 70 and b < 90, 'Map marker did not follow the drag'
    r, g, b = pixels(name, '2:2:530:430')[:3]
    assert r < 30 and g > 220 and b > 220, 'Larger map missing'
assert pixels('preview-retried', '2:2:492:421')[1] > 220, 'Right stopped working after retrying the preview'
assert pixels('hold', center)[0] > 220, 'Skipped the last video frame hold'
assert pixels('next', center)[1] > 220, 'Outside seek release stalled the slideshow'
picture = '960:480:160:160'
assert pixels('paused', picture) == pixels('still', picture), 'Dragging resumed a paused video'
assert pixels('playing', picture) != pixels('later', picture), 'Dragging back from the end froze playback'
assert pixels('advanced', center)[1] > 220, 'Slideshow did not advance after dragging back'
pointer = '60:54:620:0'
assert max(pixels('moving', pointer)) > 100, 'Missing camera cursor after motion'
assert max(pixels('idle', pointer)) < 10, 'Idle cursor stayed over the picture'
assert max(pixels('hover', '130:40:24:788')) > 100, 'Controls disappeared over Pause'
pointer = '48:50:188:338'
assert max(pixels('single-moving', pointer)) > 100, 'Missing cursor in single viewer'
assert max(pixels('single-idle', pointer)) > 100, 'Single viewer hid the idle cursor'
top = '2:2:640:28'
for kind in ['single', 'single-photo']:
    idle = kind + '-idle'
    assert pixels(idle, '1280:56:0:0') == pixels(kind + '-reveal', '1280:56:0:0'), 'Toolbar changed on movement'
    for x in (1165, 1211, 1257):
        assert max(pixels(idle, f'18:18:{x-9}:19')) > 100, f'Missing window control at {x}'
    zoom = '50:22:904:806' if kind == 'single' else '50:22:562:806'
    assert pixels(idle, zoom) == pixels(kind + '-reveal', zoom) and max(pixels(idle, zoom)) > 100, 'Missing zoom level'
for name in ['single-edge', 'single-pan']:
    for x in (150, 640, 1130):
        assert pixels(name, f'2:2:{x}:424')[0] > 220, f'Lost zoomed video in {name}'
assert pixels('single-after-zoom', center)[0] > 220, 'Right stopped working after Zoom'
timeline = '460:12:340:810'
assert pixels('single-paused', timeline) == pixels('single-after-browse', timeline), 'Space did not pause after Browse'
assert pixels('details-scrolled', '160:36:100:10') != pixels('details-next', '160:36:100:10'), 'Photo did not change'
details = '240:190:626:126'
assert pixels('details-top', details) != pixels('details-scrolled', details), 'Info did not scroll'
assert pixels('details-scrolled', details) == pixels('details-next', details), 'Info lost its position'
assert pixels('caption-full', '18:18:822:19') != pixels('details-next', '18:18:822:19'), 'Caption still visible'
assert pixels('caption-right', '160:36:100:10') != pixels('caption-full', '160:36:100:10'), 'Right lost after fullscreen'
assert pixels('caption-back', '2:2:450:300')[1] < 100, 'Escape lost after fullscreen'
assert pixels('slideshow-after-tab', top)[0] > 220, 'Slideshow did not enter the full viewport'
assert max(pixels('slideshow-after-tab', '120:32:26:794')) < 30, 'Slideshow controls did not hide'
assert max(pixels('grid-after-idle', center)) < 80, 'Escape stopped working after slideshow controls hid'
PY

# Optional real-model check. Give both surfaces enough pending images to
# focus the speed action before it disappears at the end of indexing.
if [[ -n ${BLACKPEARL_TEST_CAMERA_MODEL:-} ]]; then
    cp "$project/target/debug/libonnxruntime.so" "$GPUI_CHECK_DIR/"
    roll="$GPUI_CHECK_DIR/index-roll"
    mkdir "$roll"
    for i in {1..64}; do cp "$media/02-person.png" "$roll/$i.png"; done
    for surface in grid settings; do
        data="$GPUI_CHECK_DIR/index-$surface"
        mkdir -p "$data/camera-search-v1"
        cp "$BLACKPEARL_TEST_CAMERA_MODEL/camera-search-v1/"{*.onnx,model.safetensors,tokenizer.json} "$data/camera-search-v1/"
        python3 - "$data" "$roll" <<'PY'
import json, pathlib, sqlite3, sys
with sqlite3.connect(pathlib.Path(sys.argv[1]) / 'library.db') as db:
    db.execute('CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)')
    db.execute("INSERT INTO settings VALUES('folders',?)", (json.dumps([dict(path=sys.argv[2],kind='Camera')]),))
PY
        RAYON_NUM_THREADS=2 launch
        focus_app
        xdotool windowsize "$wid" 900 640
        click 90 218
        if [[ $surface == grid ]]; then
            xdotool key --delay 150 ctrl+f Tab Tab
        else
            click 730 74
            click 638 524
        fi
        capture indexing
        python3 - "$data" <<'PY'
import pathlib, sqlite3, sys, time
with sqlite3.connect(pathlib.Path(sys.argv[1]) / 'camera-search-v1/frames.db') as db:
    for _ in range(120):
        if db.execute('SELECT count(*) FROM frames').fetchone()[0] == 64:
            break
        time.sleep(1)
    else:
        sys.exit('Camera indexing did not finish')
PY
        capture indexed
        xdotool key ctrl+f
        xdotool type 'missing-abcdef'
        capture searched
        launch -Stop
        python3 - "$data" "$surface" <<'PY'
import pathlib, subprocess, sys
def region(name, crop):
    return subprocess.check_output(['ffmpeg', '-loglevel', 'error', '-i',
        str(pathlib.Path(sys.argv[1]) / (name+'.png')), '-vf', 'crop='+crop,
        '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'])
action = '96:28:776:62' if sys.argv[2] == 'grid' else '100:32:586:506'
assert region('indexing', action) != region('indexed', action), 'Missed the active speed button'
field = '140:22:274:64'
assert region('indexed', field) != region('searched', field), 'Ctrl+F lost after indexing in '+sys.argv[2]
PY
    done
fi

# Move a real file during Up next. The watch folder must be separate from
# the profile so this exercises the native watcher, scan and controls update.
for transition in advance paused cancelled removed; do
    data="$GPUI_CHECK_DIR/countdown-$transition"
    media="$GPUI_CHECK_DIR/episodes-$transition"
    mkdir "$data" "$media"
    ffmpeg -v error -i "$movie" -t 4 -c copy "$media/Harbor S01E01.mp4"
    cp "$movie" "$media/Harbor S01E02.mp4"
    cp "$movie" "$media/Harbor S01E03.mp4"
    python3 - "$data" "$media" <<'PY'
import json, pathlib, sqlite3, sys
root, media = map(pathlib.Path, sys.argv[1:])
with sqlite3.connect(root / 'library.db') as db:
    db.execute('CREATE TABLE media(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, json TEXT NOT NULL)')
    db.execute('CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL)')
    db.execute("insert into settings values('folders',?)", (json.dumps([dict(path=str(media),kind='Mixed')]),))
    db.execute("insert into settings values('artwork','false')")
    for n, path in enumerate(sorted(media.glob('*.mp4')), 1):
        item = dict(id=f'e{n}', path=str(path), kind='Show', title='Harbor', series='Harbor',
                    season=1, episode=n, fileSize=path.stat().st_size, available=True, matched=True)
        db.execute('insert into media values(?,?,?)', (item['id'], str(path), json.dumps(item)))
PY
    if [[ $transition == removed ]]; then
        launch -Arguments "$media/Harbor S01E02.mp4"
    else
        launch -Arguments "$media/Harbor S01E01.mp4"
    fi
    focus_app
    sleep 5
    capture initial
    case "$transition" in
        paused) xdotool key space ;;
        cancelled) xdotool key Escape ;;
        removed) python3 - "$data" <<'PY'
import pathlib, sqlite3, sys
with sqlite3.connect(pathlib.Path(sys.argv[1]) / 'library.db') as db:
    db.execute("delete from media where id='e2'")
PY
        ;;
    esac
    mv "$media/Harbor S01E02.mp4" "$data/moved.mp4"
    sleep 6
    capture refreshed
    if [[ $transition == removed ]]; then
        xdotool key n
    else
        sleep 8
    fi
    move 430 280
    capture deadline
    if [[ $transition == paused ]]; then
        # A rescan must retain a paused offer past the old deadline.
        python3 - "$data" <<'PY'
import pathlib, sqlite3, sys
with sqlite3.connect(pathlib.Path(sys.argv[1]) / 'library.db') as db:
    assert not db.execute("select 1 from settings where key='position:e3' and cast(value as integer)>0").fetchone()
PY
        click 750 736
    elif [[ $transition == cancelled ]]; then
        # Also wait past a new timer incorrectly started by the rescan.
        sleep 5
    fi
    sleep 2
    move 480 330
    capture result
    launch -Stop
    python3 - "$data" "$transition" <<'PY'
import pathlib, sqlite3, sys
root, mode = pathlib.Path(sys.argv[1]), sys.argv[2]
with sqlite3.connect(root / 'library.db') as db:
    assert not db.execute("select id from media where id='e2' and json_extract(json,'$.available')=1").fetchone()
    positions = dict(db.execute("select key,cast(value as integer) from settings where key like 'position:%'"))
    assert (positions.get('position:e3', 0) > 0) == (mode != 'cancelled'), (mode, positions)
    print('Verified watched episode change', mode, positions)
PY
done

# Populate a separate profile with synthetic titles and local artwork. A
# missing saved row and duplicate queue entry exercise the two cursor types.
export GPUI_X11_SCALE_FACTOR=1.5
data="$GPUI_CHECK_DIR/populated"
mkdir "$data"
python3 - "$data" "$movie" <<'PY'
import json, os, pathlib, sqlite3, sys
root, clip = map(pathlib.Path, sys.argv[1:])
art = pathlib.Path('src/BlackPearl.Desktop/Assets/BlackPearl.png').resolve()
db = sqlite3.connect(root / 'library.db')
db.executescript('CREATE TABLE media(id TEXT PRIMARY KEY, path TEXT UNIQUE NOT NULL, json TEXT NOT NULL); CREATE TABLE settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);')
def put(key, value):
    db.execute('insert into settings values(?,?)',(key, json.dumps(value)))
put('folders',[dict(path=str(root),kind='Mixed')])
put('queues',[dict(id='q',name='Movie night',mediaIds=['missing','m0','m1','m0'])])
for i in range(24):
    name = f'm{i}'
    path = root / (name + '.mp4')
    os.link(clip, path)
    item = dict(kind='Movie', title=f'Harbour {i+1}', year=2000+i, path=str(path), fileSize=path.stat().st_size,
                poster=str(art), id=name, available=True, matched=True, runtimeMinutes=2, overview='A small town on the coast.')
    if i >= 17:
        item.update(kind='Show', series='Observatory', title='Observatory', season=1, year=2024, episode=i-16,
                    seasonTitle='Around the horizon', seasonOverview='Three stories about the first observers of the night sky.')
    db.execute('insert into media values(?,?,?)', (name,str(path),json.dumps(item)))
    put('added:'+name, 1800000000000-i*120000)
    if i in (0, 1, 18):
        put('played:'+name,1800000000000-i*120000)
        put('position:'+name,22000)
        put('duration:'+name,90000)
db.commit()
db.close()
PY
launch
focus_app
sleep 1
capture home
move 338 288; capture resume
click 514 288; capture details
click 74 176; click 395 70; click 326 260; click 326 260
move 222 380; capture season-closed
click 1100 125; move 222 380; capture season-open
click 1100 125; move 222 380; capture season-restored
click 74 232; capture gallery
click 325 181; capture queue
# Double-click the second occurrence of the first video, after the gap.
move 470 562; xdotool click --repeat 2 --delay 100 1
sleep 1
move 768 740; xdotool key space; capture queue-player
# Replacing the binary makes /proc/<pid>/exe end in " (deleted)". The
# launcher must still find this exact development build and close its window.
cp -p "$GPUI_CHECK_DIR/blackpearl" "$GPUI_CHECK_DIR/rebuilt"
mv "$GPUI_CHECK_DIR/rebuilt" "$GPUI_CHECK_DIR/blackpearl"
launch -Stop
if xdotool getwindowgeometry "$wid" >/dev/null 2>&1; then
    echo "The old preview window survived a rebuild." >&2
    exit 1
fi
python3 - "$data" <<'PY'
import json, pathlib, sqlite3, sys
root = pathlib.Path(sys.argv[1])
db = sqlite3.connect(root / 'library.db')
assert db.execute('select count(*) from media').fetchone()==(24,)
assert db.execute("""select count(*) from media
    where json_extract(json,'$.fileVideoWidth')=480
      and json_extract(json,'$.fileVideoHeight')=270""").fetchone()==(24,)
assert json.loads(db.execute("select value from settings where key='queues'").fetchone()[0])[0]['mediaIds']==['missing','m0','m1','m0']
assert db.execute("select value from settings where key='activeQueue'").fetchone()==('q',)
assert db.execute("select value from settings where key='queuePosition'").fetchone()==('2',)
assert (root/'season-restored.png').read_bytes() == (root/'season-closed.png').read_bytes()
assert len({p.read_bytes() for p in root.glob('*.png')})==8
PY

# An overflowing catalog and independent scroll tracks. A track must move
# the content as well as the thumb, and releasing it must end the drag.
export GPUI_X11_SCALE_FACTOR=1
data="$GPUI_CHECK_DIR/scroll"
mkdir "$data"
python3 - "$GPUI_CHECK_DIR/populated" "$data" <<'PY'
import pathlib, sqlite3, json, sys
source, dest = map(pathlib.Path,sys.argv[1:])
with sqlite3.connect(source / 'library.db') as orig, sqlite3.connect(dest / 'library.db') as db:
    orig.backup(db)
    for i in range(17):
        db.execute("update media set json=json_set(json,'$.genres',json_array(?)) where id=?", (f'Genre {i}',f'm{i}'))
    queues = [dict(id=f'queue-{i}',name=f'Queue {i+1}',mediaIds=[f'm{n}' for n in range(24)]) for i in range(28)]
    db.execute("insert or replace into settings values('queues',?)", (json.dumps(queues),))
    db.execute("delete from settings where key in ('activeQueue','queuePosition')")
PY
launch
focus_app
drag_thumb() {
    local x="$1" y="$2" end="$3"
    move "$x" "$y"; sleep 0.15; xdotool mousedown 1; sleep 0.1
    move "$x" "$end"; sleep 0.2; xdotool mouseup 1
    move 222 380
}
click 74 92; move 222 380; capture shelf
# A vertical wheel step over a card must scroll the page by the same
# amount as a step over the banner, with the same first poster.
move 500 250; xdotool click 5; move 222 380; capture page-wheel
move 500 250; xdotool click 4; sleep 0.35
move 500 665; xdotool click 5; move 222 380; capture shelf-wheel
move 500 250; xdotool click 4; sleep 0.35
move 500 665; xdotool keydown Shift_L click 5 keyup Shift_L; move 222 380; capture horizontal
move 500 665; xdotool keydown Shift_L click 4 keyup Shift_L; sleep 0.35
click 1216 667; move 222 380; capture shelf-next
click 74 176; move 222 380; capture grid
# An outside left click dismisses the context menu without opening a film.
move 332 237; xdotool click 3; sleep 0.35
click 902 236; move 222 380; capture outside-left
cmp "$data/grid.png" "$data/outside-left.png"
# Export one movie, then lock only the two selected cards.
move 326 355; xdotool click 3; capture movie-menu
xdotool key --delay 130 End Up Return; sleep 0.5
xdotool keydown ctrl; click 326 355; click 532 355; xdotool keyup ctrl
move 222 380; capture selected
move 332 237; xdotool click 3; sleep 0.35; move 385 294; sleep 0.35
click 830 408; move 222 380; capture outside-submenu
cmp "$data/selected.png" "$data/outside-submenu.png"
move 327 395; xdotool click 3; capture multi-menu
xdotool key --delay 130 End Up Up Up Return; sleep 0.7
python3 - "$data" <<'PY'
import pathlib, sqlite3, sys, xml.etree.ElementTree as ET
root = pathlib.Path(sys.argv[1])
rows = sqlite3.connect(root / 'library.db')
locked = rows.execute("select id from media where json_extract(json,'$.metadataLocked')=1").fetchall()
assert sorted(locked) == [('m0',),('m9',)], locked
nfo = root.parent / 'populated' / 'm0.nfo'
assert ET.parse(nfo).findtext('title') == 'Harbour 1'
print('Verified NFO export and two-card lock.')
PY
xdotool key Escape; move 222 380
# A long queue submenu flips up to fit. Select the first item with the
# mouse, then verify that Left returns to the parent menu with the keyboard.
move 326 230; xdotool click 3; sleep 0.35
move 388 315; capture queue-hover
click 566 28; move 214 212; sleep 0.4
move 326 228; xdotool click 3; sleep 0.35
xdotool key --delay 150 Home Down Down Right; capture keyboard-queue
xdotool key --delay 150 Left Escape; move 222 380; capture closed-queue
python3 - "$data" <<'PY'
import json, pathlib, sqlite3, sys
db = sqlite3.connect(pathlib.Path(sys.argv[1]) / 'library.db')
queues = json.loads(db.execute("select value from settings where key='queues'").fetchone()[0])
assert queues[0]['mediaIds'] == [f'm{i}' for i in range(24)] + ['m0']
assert all(len(q['mediaIds']) == 24 for q in queues[1:])
PY
drag_thumb 1271 190 810; capture grid-end
click 74 232; move 222 380; capture queues
drag_thumb 1243 190 810; capture queues-end
drag_thumb 1243 790 120; click 325 189; move 222 380; capture list
drag_thumb 1243 349 788; capture list-end
click 800 229; move 222 380; capture picker
drag_thumb 1233 350 783; capture picker-end
drag_thumb 864 768 345; capture left-up
click 74 134; move 222 380; capture search
drag_thumb 1271 290 814; capture search-end
click 506 190; move 222 380; capture genre
drag_thumb 693 320 581; capture genre-end
click 542 508; move 222 380; capture filtered
click 635 190; move 222 380; capture released
xdotool key Escape; sleep .25
click 74 788; click 780 70; move 222 380; capture playback
move 1243 218; capture hover
drag_thumb 1243 215 812; capture playback-end
click 1243 180; move 222 380; capture playback-up
move 1243 210; xdotool click 5; move 222 380; capture playback-wheel
launch -Stop
# Same glyphs on both lines. A rectangular clip can cut off just the
# second line's descenders even when the layout reports two full lines.
python3 - "$data" <<'PY'
import pathlib, sqlite3, sys
with sqlite3.connect(pathlib.Path(sys.argv[1]) / 'library.db') as db:
    db.execute("update media set json=json_set(json,'$.title',?) where id='m0'",
               ('Gypsy diving\nGypsy diving',))
    # Three unfinished movies. Use dates in the past so the real Remove
    # timestamp is newer and the order is independent of queue playback.
    db.execute("delete from settings where key glob 'played:*' or key glob 'position:*'")
    for i in range(3):
        db.executemany('insert or replace into settings values(?,?)', [
            (f'played:m{i}',str(1700000000000-120000*i)),
            (f'position:m{i}','22000'), (f'duration:m{i}','90000')])
PY
launch
focus_app
click 74 92; move 222 380; capture two-lines
# A second right click should immediately switch the menu to the pill.
move 382 189; xdotool click 3; move 222 380; capture hero-menu
move 405 446; xdotool click 3; move 222 380; capture pill-menu
xdotool key Escape; capture closed
xdotool key Tab Tab; capture details-focus
xdotool key Tab Tab Menu; capture keyboard-menu
xdotool key Escape Delete; capture remaining
# After Delete, the replacement card has focus. Remove it from its own
# menu, then open the banner menu from Resume without another Tab.
xdotool key shift+F10; sleep .2; xdotool key End Return; capture banner-only
xdotool key Menu; capture resume-menu
xdotool key Escape
move 382 189; xdotool click 3; sleep .2; click 455 283; capture all-removed
launch -Stop
python3 - "$data" <<'PY'
import functools, pathlib, sqlite3, subprocess, sys
root = pathlib.Path(sys.argv[1])
with sqlite3.connect(root / 'library.db') as db:
    assert db.execute("select count(*) from media").fetchone() == (24,)
    for i in range(3):
        assert db.execute("select value from settings where key=?", (f'position:m{i}',)).fetchone() == ('22000',)
        assert db.execute("select value from settings where key=?", (f'continue-hidden:m{i}',)).fetchone()
@functools.cache
def frame(name):
    return subprocess.check_output(['ffmpeg', '-loglevel', 'error', '-i', str(root / (name+'.png')),
                                    '-f', 'rawvideo', '-pix_fmt', 'rgb24', '-'])
def region(name, left, top, right, bottom):
    rgb = frame(name)
    return b''.join(rgb[3*(1280*y+left):3*(1280*y+right)] for y in range(top,bottom))
def changed(a, b, rect):
    return region(a,*rect) != region(b,*rect)
def ink_bottom(name, top, bottom):
    for y in reversed(range(top, bottom)):
        row = region(name, 274, y, 440, y+1)
        if any(min(row[i:i+3]) > 180 for i in range(0, len(row), 3)):
            return y+1
    raise AssertionError(f'No Home title ink in {name} at {top}..{bottom}')
# At 100% WPF starts the Harbour line at 163 and places the baseline
# 35 pixels down. Its glyphs extend one pixel below it, Noto ends on it.
bottom = ink_bottom('shelf', 155, 214)
assert bottom in (198, 199), bottom
first = ink_bottom('two-lines', 138, 187)
second = ink_bottom('two-lines', 188, 237)
assert second - first == 50, (first, second)
hero = (385, 192, 673, 304)
pill = (410, 450, 695, 562)
assert changed('two-lines','hero-menu',hero)
assert not changed('two-lines','pill-menu',hero)
assert changed('two-lines','pill-menu',pill)
assert not changed('two-lines','closed',hero)
assert not changed('two-lines','closed',pill)
assert changed('closed','details-focus',(456,286,548,339))
# The Details shadow fades into the next button. Inspect the X itself,
# which used to move two pixels when the focus border changed layout.
def remove_icon(name):
    row = region(name,556,297,592,330)
    return {i for i in range(0,len(row),3) if min(row[i:i+3]) > 128}
assert remove_icon('closed') and remove_icon('closed') == remove_icon('details-focus')
assert changed('closed','keyboard-menu',(350,492,640,605))
assert changed('closed','remaining',(571,421,770,483))
assert changed('banner-only','resume-menu',(280,340,559,449))
assert changed('banner-only','all-removed',hero)
# Check both grip and contents. Nothing on the other side of the
# queue picker should move when dragging one of its two thumbs.
for name, x, rect in (
    ('grid',1271,(240,140,1150,790)), ('queues',1243,(240,160,1150,790)),
    ('list',1243,(260,320,680,790)), ('picker',1233,(900,300,1150,765)),
    ('search',1271,(240,240,1120,780)), ('genre',693,(490,310,680,575)),
    ('playback',1243,(300,190,950,780))):
    assert changed(name,name+'-end',rect), name
    assert changed(name,name+'-end',(x,160,x+1,810)), name
assert changed('shelf','page-wheel',(242,542,1200,807))
assert not changed('page-wheel','shelf-wheel',(242,542,1200,807))
assert changed('shelf','horizontal',(242,542,1200,807))
assert not changed('shelf','horizontal',(240,56,1000,390))
assert changed('shelf','shelf-next',(242,542,1200,807))
left = (310,375,800,772)
right = (910,310,1180,774)
assert not changed('picker','picker-end',left)
assert changed('picker-end','left-up',left)
assert not changed('picker-end','left-up',right)
assert changed('genre-end','filtered',(750,235,1175,710))
assert changed('filtered','released',(610,235,775,400))
assert changed('playback','hover',(1240,220,1246,260))
assert not changed('playback','playback-up',(262,205,950,790))
assert changed('playback-up','playback-wheel',(262,205,950,790))
print('Verified scrollbar dragging, menu selection, responsive lists, track paging and wheel input.')
PY
echo "Check the captured images in $GPUI_CHECK_DIR against the Windows reference."
