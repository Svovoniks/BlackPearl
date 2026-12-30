# Phone remote protocol, version 1

BlackPearl Mobile (a separate Flutter app, repository `Svovoniks/BlackPearlMobile`) controls the BlackPearl
desktop app from a phone, on the same network or across the internet. This file is the contract between the
desktop app, the room server and the phone app. A copy lives in both repositories; change both together.

## Shape

- The phone and the PC talk over one WebRTC data channel, labelled `remote-v1`, reliable and ordered. The phone
  creates it and makes the offer; the PC answers.
- The room server (the `/remote` WebSocket on the server in `deploy/`) only introduces them: it forwards signaling
  messages and hands both sides STUN/TURN servers, the same ones rooms use. Commands and state never pass through it.
- Each signaling message is signed with a key only the phone and the PC know, so the server cannot answer in the
  PC's place or insert itself: the SDP carries the DTLS fingerprints, and a forged SDP fails the signature.
- ICE finds the local network path by itself when both are at home. When no direct path exists, TURN carries the
  link.
- Both apps reach TURN servers through libdatachannel over libjuice, which speaks TURN over UDP only and skips the
  server's `?transport=tcp` and `turns:` URLs. Where UDP doesn't get out (a VPN or network that carries only TCP), a
  side would have no relay. So each app bridges one of them, TURN over TLS on port 443 when the server gives one (without
  any over TLS, TURN over TCP): libjuice speaks TURN over UDP to a socket on 127.0.0.1, and each of its sockets gets a
  connection of its own to the TURN server, carrying the same messages as RFC 8656 frames them on a stream. libjuice
  takes at most two UDP TURN servers, so it is given one UDP server from the server's list (the one on port 443 when
  there is one, else the first) and the bridge. Either relay is used only when no direct path
  works, and the UDP one normally wins over the bridge, whose relay is ready later. The PC does so from 0.3.191
  (`BLACKPEARL_TURN_TLS=off` leaves the list as the server sent it, `only` keeps the bridge alone), BlackPearl Mobile
  from 0.12.42 (debug builds' `--turn-tls-only` keeps the bridge alone). Nothing changes on the wire between them.

## Identities and keys

| Name | Form | Who makes it | Who knows it |
| --- | --- | --- | --- |
| host key | 64 hex characters, random | PC, once | PC and server (the server uses it only to derive the PC id) |
| PC id | first 32 hex characters of upper-case SHA-256 hex of the host key's UTF-8 bytes | derived | PC, server, paired phones |
| pairing code | 32 hex characters (16 random bytes) | PC, for each pairing; one use, 10 minutes | PC, and the phone that scans it |
| phone id | 32 hex characters, random | PC, at pairing | PC, that phone |
| phone secret | 64 hex characters (32 random bytes) | PC, at pairing | PC, that phone |

Hex in ids and keys is compared case-insensitively. The server computes the PC id as
`Convert.ToHexString(SHA256(UTF8(hostKey)))[..32]`, so it is upper case on the wire.

Removing a phone on the PC deletes its secret. Its signatures stop verifying at once, wherever it is.

## Pairing link

The PC shows this as a QR code (and as text to copy):

```
blackpearl://pair?v=1&pc=<PC id>&code=<pairing code>&server=<room server URL, percent-encoded>&name=<PC name, percent-encoded>
```

`server` is the base URL the PC uses for rooms, such as `https://rooms.example.com`. The phone opens `<server>/remote`
with `wss` for `https` (or `ws` for an `http://` server), keeping any path the server URL has. The Android app registers for `blackpearl://pair` so a
camera app can open it.

## Room server: `/remote`

A WebSocket carrying the room service's message envelope: JSON objects with the camelCase fields
`type`, `target`, `sender`, `text`, `data` (a string) and `number`. Fields that don't apply are omitted or null.
Messages are at most 64 KiB. `{"type":"ping","number":n}` is answered with `{"type":"pong","number":n,"data":"<server ms>"}`.

**PC** sends first: `{"type":"remote-pc","data":"<host key>","number":1}`.
The server answers `{"type":"remote-welcome","target":"<PC id>","data":"<json>"}`, where the json is
`{"iceServers":["stun:…","turn://user:pass@host:port?transport=udp", …],"forceRelay":false}`; user and password are
percent-encoded, and `forceRelay` true means both sides use only relay candidates. One connection per PC id: a new one
replaces the earlier. The connection lasts at most 6 hours; the PC reconnects and gets fresh relay credentials.

**Phone** sends first: `{"type":"remote-phone","target":"<PC id>","number":1}`.
The server answers `{"type":"remote-welcome","target":"<this connection's id>","data":"<json with iceServers>"}`,
then `{"type":"remote-online"}` if the PC is connected, or `{"type":"remote-offline"}` if not. While the phone
stays connected it receives `remote-online` and `remote-offline` as the PC comes and goes.

**Signals.** Phone → PC: `{"type":"signal","data":"<signed signal json>"}` (no target needed; the server sends it
to the PC this phone asked for, with `sender` set to the phone's connection id). PC → phone:
`{"type":"signal","target":"<phone connection id>","data":"<signed signal json>"}`; the server delivers it with
`sender` set to the PC id. When a phone's connection closes, the PC gets `{"type":"peer-left","sender":"<connection id>"}`.

An error ends the connection with `{"type":"error","text":"<reason>"}`. A PC connection replaced by a newer one gets
`{"type":"closed","text":"<reason>"}` before it ends. A `number` other than 1 is refused with a
reason telling which side to update. `/health` lists `"remote":1` when the server has this endpoint.

One connection holds a PC id at a time, so only one BlackPearl process of a library connects. Starting BlackPearl
again opens another window on the same library, for a second video; only the window that holds the library (the one
videos opened from Explorer go to) runs the phone remote, and Settings › Profile in the others says so. When that
window closes, the next one takes the library over within two seconds and connects. The phone host starts only once
no window is left: the last window to close starts it. A copy of the library on another PC has the same id: the PC
that is replaced waits a minute before taking the id back, and twice as long each time it is replaced again, up to
half an hour, so two copies left open don't take the phones from each other every minute. A PC that kept the id for
over an hour before being replaced waits a minute again.

Limits: 8 phone connections per PC at a time, and the same message rate limits as rooms.

## Signed signals

```json
{"phone":"<phone id, or \"pair\" while pairing>","session":"<32 hex>","kind":"sdp|ice|rejected","payload":"<string>","auth":"<base64url, no padding>"}
```

- `session` is new for every connection attempt; the phone makes it. The PC keeps one live session per phone, and
  a new session replaces the old one. A session that began with a pairing code keeps signing as `pair`, with the
  pairing code, for the rest of its life, even after it has paired.
- `payload` for `sdp` is the JSON text `{"type":"offer|answer","sdp":"<SDP>"}`; for `ice` it is
  `{"candidate":"<candidate line, without the a= prefix>","mid":"<media id>"}`. ICE is trickled both ways. There is
  only one media section, the data channel's, so a receiver that needs a line index uses the one in the answer (0).
- `auth` is HMAC-SHA256 with key = the phone secret's bytes (or, while pairing, the pairing code's 16 bytes) over the
  UTF-8 bytes of

  ```
  bp-remote-v1\n<direction>\n<phone>\n<session>\n<kind>\n<payload>
  ```

  where `<direction>` is `phone` for messages the phone sends and `pc` for the PC's (`phone-lan` and `pc-lan` on the PC's
  home-network socket, see "On the home network"), `\n` is a single line feed, and
  `<payload>` is the payload string exactly as sent.
- Both sides drop a signal whose `auth` doesn't verify, without answering, except for one case: when the PC doesn't
  know the phone id, or its pairing code has expired or been used, it answers once per session with an
  **unsigned** `{"phone":…,"session":…,"kind":"rejected","payload":"unknown-phone|pairing-expired","auth":""}`.
  A `pair` offer signed with a code that isn't the PC's live one (a newer code replaced it, or it was never this
  PC's) gets `pairing-expired` too, from PCs after 0.3.144; earlier ones answer it with nothing. The phone shows
  "This phone was removed from the PC. Pair it again." or "That code has expired". It is a hint only: it can't grant
  anything. A pairing offer that gets no answer at all within 20 seconds is not tried again either (the phone asks for
  a new code), as an older PC's silence about a replaced code looks the same. The hint goes through the room server
  only: a PC sends none on its home-network socket, and a phone counts one arriving there as a failed try, never as
  a reason to stop (see "On the home network").

Test vectors:

| key (hex) | text signed | auth |
| --- | --- | --- |
| `000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f` | `bp-remote-v1⏎phone⏎a1b2c3d4e5f60718a1b2c3d4e5f60718⏎0123456789abcdef0123456789abcdef⏎sdp⏎{"type":"offer","sdp":"v=0"}` | `AHCUPPyOcWPNmRtEBJ6D5PQUJwF9CV5-GHlhUpfTkX8` |
| `ffeeddccbbaa99887766554433221100` | `bp-remote-v1⏎pc⏎pair⏎0123456789abcdef0123456789abcdef⏎ice⏎{"candidate":"candidate:1 1 UDP 2122317823 192.168.1.20 50000 typ host","mid":"0"}` | `bIGb4K6s3ztFQAOUL2Q3Oof397tsk3TiGq_W2ZB3I_I` |
| `000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f` | `bp-remote-v1⏎phone-lan⏎a1b2c3d4e5f60718a1b2c3d4e5f60718⏎0011223344556677d1e4a9c03b5f7e28⏎sdp⏎{"type":"offer","sdp":"v=0"}` | `GdkJyJCxBUGJpiHHL2urH73n_M2RuZIlVaNTYTYwyhU` |
| `000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f` | `bp-remote-v1⏎pc-lan⏎a1b2c3d4e5f60718a1b2c3d4e5f60718⏎0011223344556677d1e4a9c03b5f7e28⏎sdp⏎{"type":"answer","sdp":"v=0"}` | `8PfaZ2C-qbq-HCuNntwQO9rtwXUkaGyZa_cDuwxK3EI` |

(⏎ is a line feed.)

## The data channel, `remote-v1`

UTF-8 JSON text messages, at most 64 KiB, each with a `type`.

### Opening

1. Phone → PC: `{"type":"hello","protocol":1,"app":"<app version>","device":"<phone model or name>","features":["ping"]}`.
   `features` lists what the phone does beyond the remote: `ping` when it answers the PC's pings (see "Measuring the
   link"). Phones before it send none.
2. PC → phone: `{"type":"welcome","protocol":1,"app":"<desktop version>","pc":"<PC name>","pcId":"<PC id>","canStart":true,"features":["library","watch","queues","unwatched","mark-watched","hide-continue","missing","versions","shuffle","tracks","sound","acquire","add-title","ping","media-links"]}`.
   `features` lists what the PC offers beyond the remote (see "The library and watching on the phone"), `ping`
   when it answers pings (see "Checking the link"), and `media-links` when it takes media links (see "Media links"); a PC from before them sends none. A PC that listens for phones on the home network adds where:
   `"lan":{"port":47830,"addresses":["192.168.1.20"]}` (see "On the home network").
   If the PC can't speak the phone's protocol it sends `{"type":"error","code":"protocol","message":"…"}` saying which
   app to update, and closes.
3. While pairing (the session was signed with a pairing code), the phone then sends
   `{"type":"pair","name":"<name to show on the PC>"}` and the PC answers
   `{"type":"paired","phoneId":"<phone id>","secret":"<phone secret>","pc":"<PC name>","pcId":"<PC id>"}`. The code is
   used up. The phone saves what it needs and from then on connects with its own id and secret. A paired session
   that sends `pair` gets an error.
4. The PC sends a `state` at once, then whenever it changes.

### PC → phone

`state`:

```json
{"type":"state",
 "media":true,                 // false when nothing is loaded in the player; the other playback fields are then null or absent
 "title":"Night Signal",
 "detail":"Season 2 · Episode 3 · Low Tide",
 "playing":true,
 "positionMs":1122000, "durationMs":2830000,
 "volume":64, "muted":false,
 "loop":"off|all|one",
 "shuffle":false,             // PCs whose welcome lists `shuffle`; absent from older ones
 "fullscreen":false,
 "hasPrevious":true, "hasNext":true,
 "canControl":true,            // false in a room where only whoever plays the video may control it
 "room":null,                  // or {"name":"Movie club","people":3} while the PC is in a room
 "mediaId":"<library id>",     // the library video the PC plays on its own, or null (nothing, music, or a room's video)
 "audioTracks":[{"id":1,"name":"Japanese","detail":"Stereo"}],   // PCs whose welcome lists `tracks` (see "Tracks")
 "audioTrack":1,
 "subtitleTracks":[{"id":-1,"name":"Off","detail":null},{"id":3,"name":"English","detail":"Full"}],
 "subtitleTrack":3,
 "canChangeTracks":true,
 "phoneSound":false}           // PCs whose welcome lists `sound`: true while a phone plays the PC's sound (`muted` is then the PC's own mute)
```

While playing, the phone advances the position itself from when the message arrived; the PC also sends a fresh
`state` every 5 seconds and after every seek.

`error`: `{"type":"error","code":"<short code>","message":"<sentence to show>"}` for something that couldn't be done:
`not-allowed` in a room where only the person playing the video can control it, `nothing-playing`, `not-shown`
(fullscreen while the PC isn't showing the player), `pairing` (a used or expired pairing code, or `pair` on a
paired link) and `protocol`.

### Phone → PC

`command`: `{"type":"command","action":"<action>","value":<number or bool, when the action takes one>}`

| action | value | does what the PC's … does |
| --- | --- | --- |
| `toggle` | | Space |
| `play`, `pause` | | media Play / Pause buttons |
| `seek-by` | milliseconds, negative to go back | Left / Right (±10 s) |
| `seek-to` | milliseconds from the start | dragging the timeline |
| `previous`, `next` | | P / N |
| `stop` | | S |
| `volume` | 0–100 | the volume slider |
| `mute` | | M |
| `loop` | | L (off → all → one) |
| `shuffle` | | R (Shuffle on or off; PCs whose welcome lists `shuffle`) |
| `fullscreen` | | F |
| `audio-track` | a track's `id` from `audioTracks` | choosing it in the player's Audio menu (PCs whose welcome lists `tracks`) |
| `subtitle-track` | a track's `id` from `subtitleTracks`, -1 for Off | choosing it in the player's Subtitles menu (same) |

Commands go through the same code as the PC's keys and buttons, so a room's shared-controls rule applies to them
the same way. With `canControl` false, every action except `volume`, `mute` and `fullscreen` is refused with
`not-allowed`: those three change only this PC. The track actions follow `canChangeTracks` instead.

### Checking the link

WebRTC can go on calling a link connected after it stopped carrying anything: both ends then wait for each other
forever, and the phone's requests only time out. So a phone checks the link itself with PCs whose welcome lists
`ping`: it sends `{"type":"ping","number":n}` on this channel every 10 seconds, and the PC answers at once with
`{"type":"pong","number":n}`. A phone that has heard nothing at all from the PC for 25 seconds while its own timers
kept running (it wasn't frozen in the background) takes the link as lost and connects again, as after any lost link.
A request that times out, or the app coming back to the foreground, sends a ping at once, and the link is lost if
nothing comes back within 8 seconds. The PC's own pings (see "Measuring the link") don't count as hearing from it, for
either wait: they arrive whether or not the phone's messages reach the PC.

Only the phone judges the link by pings. The PC never closes a session for silence: a locked phone's timers stop
while it sleeps, so its pings stop too, and its link must stay for the lock screen's controls. The phone also pings
while the app is in the background, whenever it is awake.

### Measuring the link

Both apps time the link, for their crash reports (when the person allows them). A phone whose `hello` lists `ping`
answers the PC's own pings: the PC sends `{"type":"ping","number":n}` on `remote-v1` every 30 seconds once it has
accepted the `hello`, and the phone answers at once with `{"type":"pong","number":n}`. The numbers are the PC's own,
apart from the phone's. A ping unanswered for 10 seconds counts as unanswered; the PC doesn't judge the link by them,
and pings a phone whose `hello` doesn't list `ping` not at all. The phone times its own pings (see "Checking the link")
and its reads on `media-v1` the same way. What either side reports holds the link's numbers and kinds only: the round
trips, how many pings went unanswered, the bytes and reads and how long they took, how long setting the link up took,
the path's kind (`direct` or `relay` on the PC, `home`, `away` or `relayed` on the phone), how the phone was introduced,
and the app versions. Never ids, names, addresses or what was read.

### Tracks

A PC whose welcome lists `tracks` puts its player's Audio and Subtitles menus in the `state`: `audioTracks` and
`subtitleTracks` list the menus' choices in their order, each with the `name` the menu leads with (usually the
language) and the muted `detail` under it, or null. Off is the choice with id -1, first in `subtitleTracks` (and
in `audioTracks` when the player offers no audio as a choice). `audioTrack` and
`subtitleTrack` are the ticked ids, or null when the menu has none ticked. The lists are the player's menus as they
are: empty before the first video has opened, and still the previous video's for a moment while the next one opens.
Ids are the player's own and last only for the loaded video.

`audio-track` and `subtitle-track` choose as a click in the menu does: an audio track also switches the subtitles to
the PC's rule for its language, and in a room the choice is the room's, for everyone. `canChangeTracks` is false where
the menus are greyed out: while the player stops a video, and in a room also for everyone but whoever plays the video
unless controls are shared, while the room's video loads or the room reconnects, and for a guest watching a converted
stream. A track command is then refused with `not-allowed`, whose message says which. An id the menu doesn't have is
ignored. The PC sends a fresh `state` after every track command, also one that changed nothing.

Unknown message types and actions are ignored, so either side can add new ones within version 1. Changing the
meaning of an existing message needs version 2.

## The library and watching on the phone

A PC whose welcome lists `library` answers `browse`; one that lists `watch` also streams videos to the phone and takes
them back. All of these messages travel on `remote-v1`, except the video and picture bytes, which use a second data
channel the phone opens beside it.

### Browsing

Phone → PC: `{"type":"browse","request":<n>,"home":false,"category":0,"query":"","parentId":null,"season":null,"page":0,"seed":0}`.
`category` is 0 for all videos, 1 films, 2 shows, 3 anime, 6 music. `parentId` with a show's entry id lists its
seasons; with a `season` as well, that season's episodes. `home` true lists Home instead: Continue watching, then
suggestions for each kind (shuffled by `seed`), then one random pick, then (PCs that list `unwatched`) up to 30 titles
not started yet, newest first. From 0.3.193 these also include, beyond the 30, every unfinished title removed from
Continue watching. `"unwatched":true` lists all of them, newest first, in pages, with location `Unwatched`; a PC that
doesn't list `unwatched` answers it as an ordinary browse.

PC → phone:

```json
{"type":"page","request":7,"total":53,"page":0,"pageSize":40,"location":"All titles",
 "entries":[{"id":"…","title":"Night Signal","caption":"Show · 2021","level":"series|season|episode|movie",
   "season":null,"episode":null,"overview":"…","kind":"Movie|Show|Anime|Music","runtimeMinutes":48,"year":2021,
   "episodes":10,"homeSection":"continue|suggestions|mystery|unwatched|null","positionMs":0,"watched":false,
   "artwork":"<token or null>","playable":false}]}
```

`playable` entries are files the phone can watch or start on the PC: films, episodes, and Continue watching entries
(which name the episode to resume even when their level is `series`). `positionMs` and `watched` are the PC's own
resume point and watched mark, as its own cards show it: a show or a season is watched once every episode the
library has is (from 0.3.156; earlier PCs always sent `false` for them), and a film or an episode also when another copy
of it is. A Continue watching entry can name a video already watched that is being watched again (from 0.3.160): it is
sent with `watched` false and its place in that rewatch as `positionMs`.
A failure is an `error` with code `browse` and the `request`.

BlackPearl's window starts the phone remote before it has read its library. After 0.3.144 a library request (`browse`,
`queues`, `watch`, `play`, `progress`, `mark-watched`, `hide-continue`, `versions`, `choose-version`) that arrives meanwhile waits for it, up to 15 seconds, and past that is an
`error` with code `loading` and the `request` (a `progress` is dropped). Earlier PCs answered from an empty library,
so a phone that connected that early got an empty Home; the phone loads an empty list again whenever the link comes
back.

### Watching on the phone

Phone → PC: `{"type":"watch","request":<n>,"id":"<entry id>","quality":"auto|original|1080p|720p|480p","network":"home|away|relayed","takeOver":false,"audio":null,"convertAnyway":false}`.
`auto` plays the file itself on the home network and a 720p conversion elsewhere. `takeOver` true, for the video in
the PC's `mediaId`, makes the PC save where it is and close its player, so the phone continues it. Nothing is left
loaded on the PC for its Play, a media key or the remote's `play` to start again; the PC's empty player says the video
went on to the phone.

PC → phone, for the file itself:

```json
{"type":"stream","request":3,"id":"…","title":"Night Signal","detail":"Season 2 · Episode 3","positionMs":1122000,
 "durationMs":2830000,"kind":"file","resource":"file/<id>","length":1834567890,"extension":".mkv",
 "quality":"original","qualities":["original","1080p","720p","480p"],"note":null,"convertible":false,
 "width":1920,"height":800}
```

`width` and `height` (from 0.3.190; left out or null before, when the PC doesn't know them, and for a conversion) are
the size of the file's picture in pixels (each at most 16384), as the PC's library read it from the file's header. BlackPearl Mobile makes a new
player's video output at that size before it opens the file, instead of after the first picture. With the size the library read,
`qualities` goes by it and the PC answers at once; for a file the library hasn't read yet, it waits up to 2 seconds for
ffmpeg to read the file, as before, and sends the size ffmpeg found.

or for a conversion (H.264 and AAC in MPEG-TS pieces of `segmentMs`, the last one shorter):

```json
{"type":"stream","request":3,"id":"…","title":"…","detail":null,"positionMs":0,"durationMs":2830000,"kind":"hls",
 "streamId":"<32 hex>","segments":708,"segmentMs":4000,"quality":"720p","qualities":["original","720p","480p"],"note":null,
 "audioTracks":[{"index":0,"language":"jpn","title":null,"codec":"eac3","layout":"5.1(side)"},
                {"index":1,"language":"eng","title":"Commentary","codec":"aac","layout":"stereo"}],"audioTrack":0}
```

A conversion carries one of the file's audio tracks. `audioTracks` lists them all in the file's order, with the
language tag and title the file gives them (null when it gives none). A track whose file names no language (Matroska
players call it English) has the language the PC identified while it played, as a two-letter code, or null. `audioTrack` is the `index` of the one the
conversion carries, or null for a video with no sound. `watch` takes `"audio":<index>` to convert with that track, as
the phone asks when its Audio menu changes the track of a conversion, or keeps it for another quality. Without one,
or with an index the file doesn't have, the PC starts with the track its own player would: the first language of
Settings › Playback that a track has, else the track the file marks as default, else the first. Before 0.3.143 a
conversion had no sound, and the answer listed no tracks.

From 0.3.169 a conversion also lists the file's subtitle tracks in file order and says which one to show.
Matching external SRT, ASS and SSA files follow the embedded tracks, up to 64 tracks in total.
Each external track uses its filename as the title and the same stream-scoped index as an embedded track.
The host keeps the local path private.

```json
"subtitleTracks":[{"index":0,"language":"eng","title":"Full","codec":"subrip","default":true,"forced":false,"burn":false},
                  {"index":1,"language":"eng","title":"Signs","codec":"ass","default":false,"forced":false,"burn":true}],
"subtitleTrack":0
```

`language` and `title` are as for audio. A track with `burn` false is sent as a file: the phone reads it on `media-v1`
as `subtitle/<streamId>/<index>` and its player draws it, so it turns on and off at once. The file is ASS for an ASS
track and SubRip for any other text, with times from 0:00 at the start of the video, as the player counts once it has
moved the conversion's first timestamp to 0:00 (its pieces carry the video's own timestamps plus 10 seconds). The PC
reads it out of the whole video the first time it is asked for, and answers `busy` until then. A track with `burn` true
can only be shown drawn into the picture by the PC: pictures (PGS, VobSub, DVB), and ASS when the video brings fonts of
its own, which the phone doesn't have. `subtitleTrack` is the `index` of the track to show, or null for none: a `burn`
track the conversion already has in its picture, or a file the phone reads and shows. `watch` takes `"subtitle":<index>`
for the track the phone shows, or `-1` for none, as it sends when its Subtitles menu turns a drawn track on or off (the
PC converts again, from where the video is), and when its user picked subtitles by hand and asks for another quality or
audio track. Without one the PC starts with the track its own player would: the first language of Settings › Playback
(of the rule for the audio's language) that a track has, `off` first meaning none, else the track the file marks as
default, else none. A track that can't be drawn in after all (it takes the PC more than 25 seconds to prepare) is
answered as none. Older PCs send neither, and their conversions carry no subtitles.

From 0.3.171 `watch` also takes the language of the tracks picked by hand for an earlier episode of the same viewing,
as the phone sends for the next one: `"audioLanguage":"ja","audioTitle":"Original"` and `"subtitleLanguage":"en",
"subtitleTitle":"Full"` (a two-letter code, and the track's title or none). Another file lists its tracks in its own
order, so an index from the last one would name another track. The conversion starts with the track in that language,
the one with that title first, ahead of Settings › Playback, even where it says otherwise; with none in that language,
Settings › Playback decides. Subtitles turned off by hand come as `"subtitle":-1`, which means the same in every file.
An `audio` or `subtitle` index wins over these. Older PCs ignore them, and the phone then switches to the track once the
conversion has started.

Both also carry, for an episode, the episodes the PC's own Previous and Next would play and the show's first episode,
which Loop all starts again from after the last one, each as `{"id":"…","title":"…","detail":"Season 2 · Episode 4"}`
or null (`previous`, `next`, `first`; `first` only when there is no `next`), and the PC's track preferences from
Settings › Playback, as two-letter language codes in priority order: `"tracks":{"audio":["ja","en"],"subtitles":["en"],
"rules":[{"audio":"en","languages":["off"]}]}`. A rule replaces `subtitles` while the audio is in its language; `off`
means no subtitles. The phone picks its starting tracks with them as the PC would. Older PCs send none of these.

`positionMs` is where to start: the PC's saved position; for a watched video, the place of a rewatch under way (from
0.3.160), otherwise 0. `note` says why the phone got the
file when it asked for a conversion (no converter, or a file already smaller). `convertible` is true when the only
reason was a file already as small as the conversion would be: the same `watch` with `"convertAnyway":true` converts
it anyway, which saves no data but gives a phone that can't play the file itself the PC's H.264 (from 0.3.167; older
PCs leave both out). The phone asks first, when its user picked that quality. The PC keeps one stream per phone; a
new `watch` replaces it and `{"type":"stream-stop"}` ends it. A failure is an `error` with the `request` and the code
`gone` (not in the library, or its drive is disconnected), or from 0.3.169 `replaced`: the phone sent another `watch`
before this one was ready, which the PC answers instead.

Phone → PC while watching, every 10 seconds, on pause, and when it stops:
`{"type":"progress","id":"…","positionMs":1180000,"durationMs":2830000,"ended":false,"final":false}`. The PC saves it
as its own playback: the resume point, when it was last played, and the watched mark once the position is within
2 seconds of the end, or `ended` is true within the last minute (or anywhere, when `durationMs` is 0). From 0.3.160,
when the video was already watched as the phone's `watch` started its stream, the phone is rewatching it: its reports
over that stream save the position as its place in the rewatch, and it stays watched, until a report that counts as the
end (as above); after that, and for a stream started on a video not yet watched, they save no rewatch place. `final` is true for the last report of a viewing. A `final` report in the last tenth of the video, as when Next skips the credits, also marks it watched, as the PC's "Next episode" button does. The PC ignores reports for
the video it is playing itself at that moment.

### Continuing on the PC

Phone → PC: `{"type":"play","request":<n>,"id":"…","positionMs":1180000}` plays the video on the PC from that
position, and answers `{"type":"done","request":<n>}` once it has started. It needs `canStart`; a refusal is an
`error` with code `not-allowed`, `in-room` (the PC is in a room), `gone`, or `opening` (BlackPearl is starting on the PC: ask again once the phone has reconnected to it). The PC ends the phone's stream before it
answers: the phone is no longer watching, and an answer queued behind video it still reads can take seconds to arrive.

On the Rust desktop, omit `positionMs` to resume from the saved position after the current player has finished
saving. Send `"positionMs":0` to start at the beginning. This applies to both individual videos and queue entries,
including requests that open the desktop from the background phone host.

### Marking watched

A PC whose welcome lists `mark-watched` takes the phone's watched marks. Phone → PC:
`{"type":"mark-watched","request":<n>,"id":"…","level":"movie|episode|series|season","season":2,"watched":true}`,
with an entry's `id`, `level` and (for a season) `season` from a library page. The PC marks it as its own check mark
does: a film or an episode marks its file (clearing it also clears the other copies of that film or episode), and a show
or a season marks all its episodes. It answers `{"type":"done","request":<n>}` once saved, or an `error` with code
`invalid` (an unknown level, or no `watched`) or `gone` (the title left the library), and the `request`. It needs no
`canStart`: the phone changes the library's marks, not what plays.

### Removing from Continue watching

A PC whose welcome lists `hide-continue` (from 0.3.168) lets the phone take a title out of Continue watching. Phone → PC:
`{"type":"hide-continue","request":<n>,"id":"…","hidden":true}`, with the `id` of a Continue watching entry (the video it
names). The title leaves the row, on the PC's Home as on the phone's, until any of its videos is played again after that,
on the PC or on a phone; its resume points and watched marks stay as they were. Until then, an unfinished title is in
Unwatched (from 0.3.193). `"hidden":false` puts it back (an Undo); without `hidden` it is taken out. The PC answers
`{"type":"done","request":<n>}` once saved, or an `error` with code `invalid` (`hidden` isn't true or false) or `gone` (the video left the library), and the `request`. It needs no
`canStart`.

### A show's versions

When the library holds several files of one episode, such as a 1080p and a 720p release in two folders, or a colour and
a black-and-white one, they are versions of it. The PC names each by the words that tell it apart from the others (its
Version pills on an episode's page), and remembers one per show: its seasons list that release of each episode, and
Next and a show's episode order follow it. A PC whose welcome lists `versions` (from 0.3.189) lets the phone choose it.

Phone → PC: `{"type":"versions","request":<n>,"id":"…","season":1}`, with the `id` of an entry of the show (a show's,
season's or episode's) and, for one season's, its number. The PC answers
`{"type":"versions","request":<n>,"versions":["1080p WEB","720p HDTV"],"chosen":"1080p WEB"}`: the names of the
releases its episodes come in, those of the most episodes first (at most 8), and the one its seasons list now (null
when none of them). `versions` is empty when there is nothing to choose. Phone → PC:
`{"type":"choose-version","request":<n>,"id":"…","version":"720p HDTV","season":1}` makes one the show's, as a Version
pill on the PC does. The PC answers `{"type":"done","request":<n>}` once saved, or an `error` with code `gone` (the show
left the library, or has no such version), and the `request`. Its season pages then list that release; the phone lists
them again. It needs no `canStart`.

### Queues

The PC's saved queues, the ones on its Queues page, are shared with the phone when its `welcome` lists the `queues` feature. A video's place is its position in the
saved queue (from 0), so a video queued twice has two places; videos the library no longer has keep their places but
are never listed.

Phone → PC: `{"type":"queues","request":<n>}`. PC → phone:
`{"type":"queues","request":<n>,"queues":[{"id":"…","name":"Evening","count":12,"upNext":3,"active":true,"artwork":"<token>"}]}`.
`count` is the videos the library has; `upNext` is the place Play continues from, as on the PC's Queues page (the
queue's place when it is the PC's active one, otherwise its first unwatched video), or null; `active` marks the queue
the PC's player uses.

`browse` with `"queue":"<id>"` answers a `page` of that queue's videos in order, and with `"episodesOf":"<entry id>"`
the show's episodes, in the order its Previous and Next follow. Their entries are the usual ones plus `"index"`, the
place (for `episodesOf`, the position in the list). A queue that is gone is an `error` with code `browse`.

`watch` and `play` take `"queue":"<id>","queueIndex":<place>`. The video plays as part of that queue: for `watch`, the
answer's `previous`, `next` and `first` are the queue's playable videos around the place (each with a `queueIndex`),
and `"queue":{"id":"…","name":"…","index":<place>}` echoes it. A place that no longer holds the video falls back to the
video's first place, and a queue that doesn't have it to the show's episodes. On the PC, `play` makes the queue its
player's, as playing it there does; with BlackPearl closed, the phone host saves it so BlackPearl opens on it.

The `state` carries `"queue":{"id":"…","name":"…","index":<place>}` while the PC plays a video from a saved queue (not
in a room), or null.

### Getting what's missing

A PC whose welcome lists `missing` lists placeholders when a `browse` adds `"missing":true`: missing and upcoming
episodes in the shows that have a playable file, and the shows and films added with **Add title** before any of their
files, the same ones the PC's own Library shows. Their entries have `"placeholder":true`, `"playable":false` and the
`airDate`; a show or season is a placeholder only when it has no file at all. A browse without `missing` lists files
only, as before.

A PC that also lists `acquire` runs its acquisition plugins (PLUGINS.md) for the phone, step by step as its own
**Acquire** picker. The phone names a placeholder `episode` or `movie` by its entry id, or a `season` by any entry of the
show and the season's number; the PC works out the request, its folders and the plugins from its library, and the
phone never sees them. Each request carries `id`, `level` and `season` this way:

- `acquire-options` → `{"type":"acquire-options","request":n,"name":"Harbor Lights S01","scope":"season","title":"…","year":2023,"season":1,"contentType":"show","episodes":[{"season":1,"episode":3,"title":"…","airDate":"…","upcoming":false}],"episodeCount":1,"plugins":[{"id":"…","name":"SubsPlease","description":"…","interactive":true,"timeoutSeconds":120,"options":{"query":"…","sourceUrl":null,"resolution":null,"filter":"","episodeOffset":null,"providerSeason":null}}],"plugin":"<the one to start with>"}`.
  `options` are those the PC's picker would start that plugin with (what **Remember** saved, or the title). No
  `plugins` means none gets this kind of title. An `error` with code `nothing-to-acquire` says why there is nothing.
- `acquire-browse` with `plugin`, `action` (`search` or `releases`) and `options` → `{"type":"acquire-results","request":n,"success":true,"message":"…","stage":"shows|releases|null","choices":[{"id":"…","title":"…","detail":"…","matches":true,"episode":"S01E03","code":"S01E03","resolution":1080,"suggestedFilter":"…","assignable":false}],"total":12,"picks":["<id>"],"best":"<id>"}`.
  Releases come ranked as the picker ranks them, and `picks` are the best release of each episode (**Select best
  matches**). For titles, `best` is the one that is clearly this show or film, which the picker would open by itself.
  A search ignores `sourceUrl`; to list a title's releases, send `releases` with its `id` as `sourceUrl` and its title as
  `query`. A release's `id` is a short one the PC gives this phone for its last list (plugins' own can be long magnet
  links, and a season of them didn't fit in a message); `acquire-start` names releases by them, and one from an older
  list is refused with code `stale`. A phone's newer `acquire-browse` stops its older one, which is answered with an `error` coded `replaced`.
  Plugins may take up to their `timeoutSeconds` to answer.
- `acquire-start` with `plugin`, `options`, `selected` (release ids) and `remember` → `{"type":"acquire-done","request":n,"success":true,"message":"…"}`
  once the plugin has finished, which BlackPearl's window shows too when it's open. A plugin without `interactive` ignores `options` and
  `selected`. `remember` saves the plugin and its options for the title's season, as the picker's checkbox does.

A PC that lists `add-title` looks titles up and adds them as its **Add title**:

- `title-search` with `query` (2 to 100 characters) → `{"type":"title-results","request":n,"results":[{"key":"…","title":"…","year":"2025","kind":"Show|Anime|Movie","type":"tv|movie","provider":"tmdb|tvmaze|wikipedia","overview":"…","upcoming":false,"poster":"<token or null>","existing":<entry or null>}],"warnings":[]}`.
  `existing` is the library's entry for a title it has already, as a `page` lists it, to open instead. `poster` reads
  as `art/<token>/<width>`, fetched from the provider the first time.
- `title-details` with `key` → `{"type":"title-details","request":n,"key":"…","title":"…","year":"…","kind":"Show","provider":"tmdb","overview":"…","runtimeMinutes":null,"releaseDate":null,"upcoming":false,"movie":false,"poster":"…","seasons":[{"number":1,"episodes":8,"aired":8}],"existing":null}`.
- `title-add` with `key`, `kind`, and for a show `seasons` (the numbers to track), `addNewSeasons` and `watchedThrough`
  (watched through that season, 0 for none), or for a film `seen` → `{"type":"title-added","request":n,"entry":<entry>,"already":false}`,
  the entry to open. A show needs at least one season (`no-seasons`); a key the phone wasn't given is `gone`.

### The media channel, `media-v1`

The phone opens a second data channel labelled `media-v1`, reliable and ordered, with the first. A PC that doesn't
know it closes it. The phone asks with text messages:

`{"type":"read","id":<u32>,"resource":"<resource>","offset":<bytes>,"count":<1 to 262144>}`, and
`{"type":"cancel","id":<u32>}` for a read it no longer needs.

Resources: `file/<id>` (the video of the phone's current `file` stream), `stream/<stream id>/<piece>` (a piece of
its current conversion), `subtitle/<stream id>/<index>` (a subtitle track of its current conversion, sent as a file)
and `art/<token>/<width>` (an entry's picture as JPEG, at most `width` pixels wide, 64 to
1280, never enlarged). A token names the same picture in every BlackPearl process on the PC: after 0.3.144, one handed
out by the phone host still works once the app has taken over, and the other way round. The phone asks again for a
picture that didn't come, a few times, further apart each time.

The PC handles ordinary reads in request order. On a TV connection, My Camera thumbnail reads can finish out
of order and their frames can interleave with other replies. Match each frame to its read ID and use the
frame offset to place its bytes within that reply. Each binary frame carries up to 16 KiB of data after
a 24-byte little-endian header:

| bytes | field |
| --- | --- |
| 0–3 | read id (u32) |
| 4–7 | offset of this frame's data in the reply (i32) |
| 8–11 | the reply's length (i32); shorter than `count` at the end of the resource, 0 past it |
| 12–15 | reserved, 0 |
| 16–23 | the whole resource's length (i64) |

A read that can't be answered gets a text `{"type":"read-error","id":<u32>,"code":"busy|gone|invalid|failed","message":"…"}`.
`busy` means not ready yet (a piece still converting): ask again shortly. Each media channel queues up to 64 ordinary
reads. TV requests for `camera/<id>/thumb` and `camera/<id>/warm` share a separate queue of 32 with up to four reads in progress.
The PC answers `busy` when the corresponding queue is full.

### Media links

A single connection carries little over a relay or a long way: its congestion control slows it after each lost packet,
the more the longer the round trip, so a phone behind a VPN read video at 0.6 Mbps from a PC that uploads at 10. Several
connections side by side each get their own share. A PC whose welcome lists `media-links` lets a phone open up to four
more connections beside its link, each with only a `media-v1` channel, read exactly as the link's own. BlackPearl Mobile
opens four once the link's path is `away` or `relayed`, and closes them when the path is `home` again; on the home
network one connection is fast, and the phone opens none.

They are signaled on `remote-v1`, which the session already trusts, with the same STUN and TURN servers and relay
setting as the link. Phone → PC: `{"type":"media-link","link":<1 to 4>,"sdp":"<offer>"}` opens media link `link`
(replacing one by that number), `{"type":"media-link","link":<n>,"candidate":"<candidate line without a=>","mid":"0"}`
adds a candidate to it, after its offer, and `{"type":"media-link","link":<n>,"close":true}` closes it. PC → phone:
`{"type":"media-link","link":<n>,"sdp":"<answer>"}`, its candidates the same way, and
`{"type":"media-link","link":<n>,"closed":true}` when one fails or closes on its own; the phone opens it again a few
seconds later, later after each one that didn't open. The PC handles a session's media link signals in the order they
came, ignores numbers out of range, and closes all of a session's media links with it. A paired phone only.

Each media link's reads are answered in order, as on the link's own channel, and up to 64 are queued on each. While
any is open the phone sends new reads only on media links, each to the one with the fewest in flight (at most eight
each), and the link's own connection carries no video, so its commands, answers and pings never wait behind it. A
media link that closes has its reads sent again on the others, under new ids, or on the link's own channel when none is
left. Frames on media links don't count as hearing from the PC (see "Checking the link"): only the link's own channel
says the link works.

## Sound on the phone

A PC whose welcome lists `sound` plays the sound of what it plays on the phone instead, while its picture stays on the
PC: headphones on the couch. The PC goes quiet (as muted, without changing its own mute) while any phone has the sound,
and its Mute button, M or a phone's `mute` command brings the sound back to the PC.

Phone → PC: `{"type":"listen","request":<n>,"on":true}` (or `false` to give the sound back). The PC answers
`{"type":"listen","request":<n>,"on":true}`, or an `error` with the `request`: `in-room` (not while the PC is in a room).
It then sends, unasked, what to play whenever that changes (another video, another audio track, nothing playing):

```json
{"type":"sound","on":true,"stream":{"streamId":"<32 hex>","source":"<16 hex>","segments":708,"segmentMs":4000,"durationMs":2830000},"why":null}
```

`stream` is the sound of the PC's current video in its current audio track, as AAC in MPEG-TS pieces of `segmentMs`,
read on `media-v1` as `stream/<streamId>/<piece>` like a conversion, and on the video's own clock (piece 0 starts at
0:00). It is null while there is nothing to play, with `why` saying why when it isn't simply that nothing plays
(`"The PC's audio is turned off for this video."`, `"This video has no sound."`). `{"type":"sound","on":false,"why":"…"}` means the PC took the sound
back (its Mute, or it couldn't convert the sound); the phone stops and says why.

The phone follows the picture by asking where the player is, about once a second:
`{"type":"clock","request":<n>}` → `{"type":"clock","request":<n>,"source":"<16 hex or null>","positionMs":1122340,"playing":true}`.
The PC answers at once from the thread that received it, with the position of the picture on screen (libVLC's
position less the 60 ms it runs ahead of its output), so the phone can take half the round trip as the answer's time on
the way. `source` names the video, as `stream.source` does: an answer about another video means its sound is on the way.
The phone plays a few percent faster or slower to close a small gap and seeks for one over 200 ms; its user can move
the sound later or earlier for headphones that take their own time.

A phone that stops asking for 10 seconds (its link dropped included) is taken to be gone, and the PC plays its sound
again. A phone that comes back asks with `listen` again. Joining or hosting a room gives the sound back to the PC
(`{"type":"sound","on":false,"why":"Sound on the phone isn't available in a room."}`).

## While BlackPearl is closed

With **Phones can browse and watch while BlackPearl is closed** on (Settings › Profile › Phone remote, on by default),
BlackPearl starts a small process of itself with no window, `BlackPearl.exe --phone-host`, once it has closed, and
optionally at Windows sign-in (`--phone-host --signed-in`, from a `Run` entry named `BlackPearl phone access`). It
connects for phones with the same key, so to a phone it is the same PC: its `welcome` offers `library`, `watch`, `queues`, `unwatched`, `mark-watched`, `hide-continue`,
`missing`, `versions`, `acquire` and `add-title`, its state says nothing is playing, and the remote's commands get `error` `nothing-playing`. Browsing, watching, watched marks,
removing from Continue watching, progress, Acquire and Add titles work as with the app: the host loads the acquisition plugins and the TMDB key as the
hourly auto-download check does. Like the app, it watches the library folders and scans them a few seconds after files arrive or leave, and after a
plugin succeeds, so what a phone acquired plays on the phone once its files are there. Its scans leave the files of a library folder that is offline
(an unplugged drive) as they were, where the app's show them as unavailable: nothing would scan again to bring them back while BlackPearl is closed.
A plugin still running when BlackPearl opens is stopped, as when BlackPearl closes during one, and the host waits a few seconds for it before ending. Continuing on the PC opens BlackPearl with the video (`--play-id <id>`), which plays it
from the position the host saved once its library has loaded.

The host shows an icon in the notification area whose menu opens BlackPearl or turns the host off. It ends once
BlackPearl has the library open again: after the room server has handed the PC's id to the app (at most ten seconds),
so phones are never left with neither. The phones then reconnect to the app as after any dropped link. BlackPearl
doesn't start the host when it closes to install an update or as Windows signs out, and a build started with
`BLACKPEARL_PHONE_HOST=off` (as `scripts/dev-launch.ps1` does unless `-PhoneHost`) never starts it or changes the
sign-in entry.

## On the home network

When the room server can't introduce a phone to its PC (the server or the internet is down, or the server says the PC is
offline because the PC has lost its internet), a phone on the same network as the PC can still reach it. PCs after
0.3.146 listen for phones on a port of their own and speak the room server's `/remote` protocol there, for their own PC
id only. Nothing on it is trusted more than the room server is: the same signed signals, checked the same way.

**Where.** TCP port 47830, or, when another program has it, the next free one up to 47839. The PC tries the port it used
last first. Its `welcome` (see "Opening") says where it listens: `"lan":{"port":47830,"addresses":["192.168.1.20"]}`, its
IPv4 addresses on adapters that are up, those with a gateway on wired or wireless adapters first, at most eight. `lan` is
left out while the PC isn't listening (every port taken, or one BlackPearl process handing the port to the other), and a
phone then keeps what it knew. The phone stores it per PC and replaces it from every `welcome` that has one. There is no
discovery: a PC whose address changed while the room server was down is found again once the server is back.

**The socket.** `ws://<address>:<port>/remote`, a plain WebSocket. As with the room server, the socket isn't trusted;
the signals are signed. The phone sends `{"type":"remote-phone","target":"<PC id>","number":1}`, and the PC answers
`{"type":"remote-welcome","target":"<this connection's id>","data":"{\"iceServers\":[],\"forceRelay\":false,\"session\":\"<32 hex>\"}"}`
and `{"type":"remote-online"}` at once. A target that isn't this PC's id gets `{"type":"error","text":"This is another PC."}`
and the connection closes, and a `number` other than 1 an error saying which side to update. Then `signal` goes both
ways as through the room server (the PC's carry no `sender`), and `ping` is answered with `pong`. There is never a
`remote-offline`. Any other HTTP request is answered 404.

**Its signatures and session.** Anyone on the network can see what the socket carries, and a signature says nothing
about when it was made. So signals on this socket are signed for it: with the direction `phone-lan` for the phone's and
`pc-lan` for the PC's (see "Signed signals"), never `phone` or `pc`. The PC takes only `phone-lan` signals on its socket
and only `phone` ones through the room server, and the phone checks the PC's under `pc-lan` here and `pc` there: a signal
made for one path is worthless on the other. And each connection hands its phone the session id to use: `session` in its
`remote-welcome`. The phone makes its one offer on that socket under it, and only the socket's first `remote-welcome`
counts: a welcome without a session id gets no offer, and a later welcome or `remote-online` on the same socket gets none
either. The PC takes on that connection only signals of that session: offers and candidates
seen elsewhere and sent again carry another session id and are ignored. The id is 8 random bytes followed by the first 8
bytes of HMAC-SHA256, keyed with the UTF-8 bytes of the host key, over `bp-remote-lan\n` and those 8 bytes, as 32
lower-case hex characters, so the PC also knows one when it comes through the room server (refused there too, also after
a restart). Through the room server the PC also refuses an offer under a session id it has already seen from that phone
(or pairing code) since it started; the phone makes a new one for every attempt.

**What a device at the address can do.** The phone tries the PC's stored addresses on whatever Wi-Fi it is on, so another
device may answer there: on another network, the same private address can be anyone's. Such a device learns the PC's id
(the phone asks for it by id) and the phone's id, and sees the phone's offer (its own addresses on that network and its
DTLS fingerprint) and candidates, signed under `phone-lan` and a session id the device chose. It can't use them: the PC
refuses `phone-lan` signals through the room server, and on its own socket refuses any session id but the one it handed
out. It can't answer as the PC, which takes the phone secret, so the phone never opens a link to it and sends it no
commands or requests, and it can't learn the phone secret or the pairing code. What it can do is make that try fail,
whatever it sends or doesn't: an unsigned `rejected` hint, an `error`, a closed socket or silence all end the try as one
that didn't link up, and the phone shows its own words for it, never the socket's. Nothing on that socket stops the
phone or asks for pairing again; the phone goes on with its usual retries, starting with the room server, and comes back
to the address further apart each time (up to every 5 minutes while it is still there).

On this path neither side uses STUN or TURN servers: ICE finds the direct path with the two devices' own addresses. The
phone ignores `iceServers` and `forceRelay` from this socket's unsigned welcome, so whatever answers at the address can't
choose its relay or force one. A room server's `forceRelay` can't be kept without a relay; the PC's log notes
`relayIgnored`.

**Limits.** At most 8 connections, and at most 4 from one address that haven't proved themselves. A connection proves
itself with a signal of its handed-out session that verifies as `phone-lan` with a phone's secret or the live pairing code, and that
opens a session or belongs to the live one. When full, the longest-waiting unproven connection of the address holding
the most makes room; when every one has proved itself, the new one is closed. A phone keeps one proven connection: its
newer one replaces the older. The HTTP request is at most 8 KiB, and it and `remote-phone` must arrive within 10
seconds. Messages are at most 64 KiB, at the room server's rate for phones (bursts of 120, 60 a second). A connection
that hasn't proved itself within 30 seconds is closed, and none lasts more than 6 hours.

**Which path the phone takes.** The room server first, always. The phone tries the home network when it has an address
for the PC and the room server can't be reached, refuses the connection, closes it before the link is up, or says the PC
is offline (then again while it waits). It tries only while on Wi-Fi or Ethernet, and on Android opens those sockets on
the Wi-Fi even when Android has made mobile data the default because the Wi-Fi has no internet. It connects to every
address at once and keeps the first that greets it as the right PC within 4 seconds; when none does, it shows the room
server's failure as before. After a try that didn't end in a link (no address answered, or the one that did never linked
up) it waits 20 seconds before the next, then twice as long each time up to 5 minutes, whatever the room server does meanwhile; a network change, the app coming back to the screen, or
Try again start that over. Once the link is up, which path introduced it doesn't matter, and the next attempt starts with
the room server again. Pairing uses the room server only: a pairing code comes with the server's address and nothing
else.

**Firewall.** Windows asks once, when BlackPearl first listens, whether to let it accept connections; its installer is
per-user and can't add a rule. The phone host is the same program, so the same answer covers it. Settings › Profile ›
Phone remote reads Windows Firewall's settings and rules for BlackPearl, without changing them, and says whether they
let phones in on the network the PC is on, and how to allow it when they don't. It can't see other firewalls' rules,
and says so when Windows lists one.

**Handing over.** One BlackPearl process of a library listens at a time, the one that also holds its room server
connection (see "While BlackPearl is closed"). BlackPearl lets go of the port as it closes, before it starts the phone
host, and the phone host as it ends. The process taking over waits for the port, up to 30 seconds, rather than moving
to another, so phones find it where they knew it. A phone's link drops as they hand over, as it does through the room
server, and the phone reconnects.

**Older versions.** PCs up to 0.3.146 don't listen and send no `lan`. A phone that knows no address for a PC never tries
the home network, so with those PCs, and with PCs it hasn't connected to since they gained this, it behaves as before.
BlackPearl Mobile up to 0.8.2 ignores `lan` and connects only through the room server.

Development builds started with `BLACKPEARL_PHONE_LAN=off` don't listen; with `=loopback` (as `scripts/dev-launch.ps1`
starts them unless `-PhoneLan`, and as the checks do) they listen on 127.0.0.1 only and say so in `lan`: a build in a
new folder listening on the network would raise Windows Firewall's question each time.

## Diagnostics

The PC writes the phone remote's progress to its diagnostics log, `logs/diagnostics.jsonl` in the app's data folder
(`logs/phone-host/` for the phone host), so a phone that couldn't connect can be traced afterwards. Records name a
session and a phone by the first 8 characters of their random ids, and never hold keys, secrets or pairing codes.

| Kind | When |
| --- | --- |
| `remote-start`, `remote-stop`, `remote-off` | The link to the room server starts or stops, or the phone remote is turned off |
| `library-taken-over` | A window opened while another one had the library took it over once that one closed, and with it the phone remote (when on) |
| `remote-server` | The room server link changes state: `ready` (with the attempts that failed before it), `lost`, `unreachable` (with the error), `refused`, `replaced`, `outdated-server`, `invalid-address`. A state that repeats is written once. |
| `remote-signal-refused` | A signal the PC turned away, once per session and reason: `unknown-phone`, `pairing-expired`, `bad-signature`, `too-many-sessions`, and for signals sent again `wrong-session` (on the home network, not the session its connection handed out), `lan-session` (through the room server, a session handed out on the home network), `repeated-offer` (an offer seen before) |
| `remote-session-opened` | A phone's offer starts a session: whether it pairs, replaces an earlier session, how many STUN and TURN servers it may use, and `via` (`server` or `lan`), with `relayIgnored` on the home network when the room server asks for relay only |
| `remote-session-state` | The connection's state changes, with the candidates gathered on each side by type, and `direct` or `relay` once connected |
| `turn-bridge` | A connection of the TURN-over-TLS bridge: `connected` (how long it took), `failed` (the error's type), `closed` (the reason, how long it lasted, bytes each way). No addresses. |
| `remote-session-channel`, `remote-session-greeted`, `remote-session-paired` | The data channel opens, the phone's `hello` is accepted (with its app version, and `pings` when it answers the PC's), pairing completes |
| `remote-session-refused` | `protocol` (with the phone's protocol), `pairing-expired`, `already-paired` |
| `remote-session-closed` | Once per session, with the first reason (`failed`, `disconnected`, `closed`, `channel-closed`, `replaced`, `removed`, `protocol`, `unreadable-offer`, `stopped`), its age, its path, and `via` |
| `remote-media-link` | A media link (see "Media links"): `opened` (and whether it replaced one by its number), `connected` with its path and how long it took, `closed` with why (`phone`, `failed`, `disconnected`, `closed`, `channel-closed`, `unreadable-offer`) |
| `remote-lan` | The home-network listener: `started` (its port, whether it moved from the one it tried first, `any` or `loopback`, how many addresses it gives phones), `waiting` (for the other BlackPearl process to let go of the port), `busy` (every port taken), `stopped`; `opened` and `closed` for each connection (a short random id, the reason, whether it proved itself); `refused`, once per reason a minute (`too-many-connections`, `too-many-from-address`, `bad-request`, `wrong-pc`, `protocol`, `too-large`, `rate`, `unproven`), with `evicted` and `superseded` among the reasons connections close; `port-not-saved` when the port couldn't be remembered; and `firewall` when what Windows Firewall decided changes (`allowed`, `off`, `blocked`, `undecided`, `unknown`, the network's category, and other firewalls Windows lists). No addresses. |
| `phone-read-failed`, `phone-resource-missing` | A read on `media-v1` failed, with the kind of resource; and why the PC had nothing for it (`no-video`, `other-video`, `not-converted`, `other-stream`, `no-such-piece`, `no-such-sound-piece`, `no-such-subtitle`, `unreadable-subtitle`, `no-converter`, `unknown-picture`, `missing-file`, `unreadable:<error>`, `malformed`) |

## Samsung TV on the home network

A host with `tv-targets-v1` supports a separate TV role. The TV uses the PC's LAN `/remote` WebSocket, the `remote-tv` greeting and the same signed LAN signaling and WebRTC data channels as a phone. It shows a random 16-byte code in hex, also encoded as `blackpearl://tv?v=1&code=…`. A user enters the code on the PC or authorizes it from a paired phone. A two-minute, one-use TV invitation is separate from phone pairing. The TV keeps its individual pairing credential in Samsung WidgetData where available.

The PC associates `television` and `controlTv` with the stored pairing. Both default to false for old records. A phone needs the PC's TV permission and a direct home connection. A TV may browse, list queues, watch, request artwork and its own stream pieces, save progress and stop streaming. Its optional edit permission controls manual watched marks and Continue watching changes. TV credentials cannot control the desktop player or pair other clients.

* `tv-enroll` takes `code`. `tv-targets` returns `done` with `targets`, each with `id`, `name` and, when active, a current `session` and `state`. A TV reports `tv-state` with increasing `revision`, `state`, `version` and `idle` every 1.5 seconds. The host expires a display after 12 seconds of silence.
* `tv-command` takes `id`, `session`, `action` and `value`. `play` carries an item ID, optional `positionMs` and optional `queue` with `id` and `index`. Other actions are `toggle`, `seek`, `skip`, `previous`, `next`, `stop`, `loop`, `audio`, `subtitle`, `key` and `search`. Position, duration and offsets are milliseconds.
* The host forwards a per-request token in `controller`. The TV returns `tv-result` with that token, `request` and an optional `error`. For play, it waits for playback to start. The host verifies the target and requesting session and answers the phone with `done` or `error` and `target`. A disconnected phone leaves TV playback running.
* A locally enrolled Windows PC may send `tv-prepare` only after checking a signed release. The TV responds with `tv-ready` and the matching `nonce` only when foreground and idle. Packages never travel over the playback channel. The optional built-in installer uses a direct Developer Mode connection to the enrolled home IPv4 address. Older SDK enrollments continue to use their configured tools. `tv-update-error` clears the installation screen if the session is still active.

### My Camera

A TV receiving `camera-v1` in the welcome can send `camera` with an optional `folder` ID and an item `offset`. Omitting the folder lists camera roots. Offset zero opens a snapshot of that directory. A `page` response contains `total` and `entries`, each with an opaque `id`, filename in `title`, `level` (`folder`, `photo` or `video`) and `modified` (milliseconds since year 1 for sorting). Increment the offset by the number of entries received. Reopen the parent on Back.

With `camera-folders-v1`, include `keep` with the chosen folder IDs when changing directories. The host retains only selections from the current listing, its ancestors and the previous selection. A `camera` request with `folders` instead of `folder` returns a separate paged slideshow snapshot, sorted by filename across the requested directories and all their visible descendants. Overlapping selections visit each directory once. With no explicit selection, send the open directory ID or all camera root IDs at the top level. Repeat the same list of IDs on each page. This leaves the browsing snapshot intact. Opening a new directory resets the slideshow snapshot.

For this TV's current listing or slideshow, read `camera/<id>/thumb` for a preview or `camera/<id>/photo` for a display JPEG. The TV may request `prepare-stream` for an upcoming camera video. Playback still requires `watch`, which rechecks the listing and file and can promote the prepared stream. Camera items have no saved progress. The PC checks folder ownership and exclusions again before opening the file. Phones and room guests do not receive the camera catalog.

With `camera-warm-v1`, a TV can read `camera/<id>/warm` at offset zero to fill the PC's thumbnail cache. Only files in that TV's current directory listing are eligible. The reply is a single byte. A value of 1 means advance to the next file, including when the file was already cached or could not be decoded. A value of 2 means the shared idle worker is busy and the TV can retry later. A value of 0 stops the pass, for example when the cache is full. Request one file at a time after nearby thumbnails have loaded and the grid has been idle for 1.2 seconds. Cancel on scroll or when leaving the grid.

### Optional TV stream preparation

A TV that receives `tv-stream-v1` in the PC welcome may send `prepare-stream` with the same item and track choices as `watch`. The reply is a stream description. Opening a title can prepare its first data without starting a viewing, taking over the desktop, or accepting progress. Each TV has one preparation. It expires after 30 seconds, on disconnect, on `stream-stop`, or on `discard-stream`. A later `watch` can include `prepared` with that stream ID. The PC checks the selection and file revision again. The TV reuses its buffered data only when the returned ID matches.

* Both requests may include `directAvc` and `directHevc` based on the TV's MSE codec support. With automatic quality the host can return the source resolution. Choosing a smaller resolution, burning in subtitles, tone mapping or an unsupported video format uses H.264/AAC HLS. Older clients continue to receive HLS.
* A `direct` reply includes the original byte `length`, actual `quality`, selected tracks and `audioOnly`. The paired TV can read the original bytes of this file, including other tracks and embedded metadata. Use `stream/<streamId>/b<N>` for zero-based 256 KiB blocks. Each block has a separate length and offset. The final block can be shorter. The TV never receives a path or a phone's `file/` resource.
* For `audioOnly: true`, numeric `stream/<streamId>/<N>` reads return the selected audio converted to 48 kHz stereo AAC in ADTS. Pieces start at the first whole 1,024-sample packet at or after the boundary given by `segmentMs`. Only piece zero includes an extra initial encoder priming packet. For HLS the numeric resources remain MPEG-TS.
* If the player cannot open or decode a direct stream, retry `watch` once without direct codec flags at the same playback position, keeping the selected tracks. Only the active stream can report viewing progress.

### Local Samsung TV signing (experimental)

1. Enable **Settings → Profile → Phone remote** on the Windows PC. Choose **Add Samsung TV**. On the TV, enable Developer Mode, enter the Windows PC address and restart. Select a TV or enter its private IPv4 address. Discovery only shows responding Samsung devices on the home network.
2. Use the displayed device ID (DUID) in [Samsung Certificate Manager](https://developer.samsung.com/smarttv/develop/getting-started/setting-up-sdk/creating-certificates.html) on a development computer. Sign in there. Keep the original author certificate and add this TV to the distributor certificate. If required, permit installation through Device Manager and restore the Windows PC as Host PC IP afterwards.
3. Transfer your two password-protected .p12 files privately and import them in BlackPearl. Use the certificate passwords. Keep your Samsung account password out of BlackPearl. Choose **Back up keys** for an encrypted portable backup. The PC stores the profile under the current Windows account using DPAPI.
4. Install and pair. Choose **Save for updates** or, for an already paired TV, keep the TV app open and choose **Manage TV** under **Paired phones and TVs**. After a change in IP address, reconnect the same TV and save its profile again. Renew distributor certificates by importing the new pair with the original author.
5. **Check for TV update** waits for the TV library to be idle. Local signing requires a separate **Install** click for the offered version unless **Install TV updates automatically** is on. Turning it on is optional. If you remove a pairing the encrypted profile remains for re-pairing. Keep your backup before deleting the profiles directory.

A local enrollment takes precedence over private enrollment below. It uses a per-pairing `.local` file and a per-device protected profile under `%LOCALAPPDATA%\BlackPearlTV\profiles`. The pinned publisher key authenticates `portable.json` from the TV repository's latest stable release. Windows verifies the release tag, hash, app identity and exact archive contents, applies and checks both widget signatures and confirms the device ID before staging. The TV decides whether to accept them. Installation never falls back to uninstalling. Hardware verification is still required.

### Private Samsung TV updates (experimental)

Updates are off by default. Pair the TV first, then follow the [TV enrollment guide](https://github.com/Svovoniks/BlackPearlTizen#updates) on the Windows PC that runs BlackPearl. The stable Windows build includes the installer and needs no separate SDK. It requires the TV to permit that PC in Developer Mode. Choosing **Check for TV update** alone does not enroll a TV. Existing SDK enrollments keep using their configured tools and signed, unencrypted widgets. Linux and development builds support pairing and playback but cannot install TV updates.

The per-TV settings in `%LOCALAPPDATA%\BlackPearlTV\<TV ID>.json` must select `"transport":"builtin"` and include the TV address, HTTPS feed, channel, pinned RSA public key and private feed read key. Protect this file. Remove it to stop future checks. The PC checks when the paired TV app is open and idle, at most every ten minutes unless a check is requested. It installs only a newer version from a signed, unexpired manifest. The encrypted package contains a 12-byte nonce, 16-byte authentication tag and AES-256-GCM ciphertext. The signed SHA-256 digest covers the decrypted widget. The TV enforces Samsung signatures and device eligibility. Reopen the app to confirm the new version. BlackPearl never removes the app to force an upgrade.

From Windows version 0.3.197, the official feed uses [GitHub Releases](https://github.com/Svovoniks/BlackPearlTizen/releases). The PC recognizes the previous official branch URL automatically. It retrieves the latest stable manifest and pins the encrypted package download to the signed version. Only the official GitHub URLs permit release redirects. Other feeds still require direct links. Leave the TV library visible without input for 90 seconds, even for a manual check.

The enrollment script writes this format, replacing the example values with the TV's LAN address and the keys from the private enrollment bundle. The filename uses **Copy TV update ID** from the paired TV. Keep the signing private key on the release side.

```json
{
  "address": "192.168.1.50",
  "transport": "builtin",
  "feed": "https://github.com/Svovoniks/BlackPearlTizen/releases/latest/download/manifest.json",
  "channel": "private",
  "publicKey": "-----BEGIN PUBLIC KEY-----\n...\n-----END PUBLIC KEY-----",
  "feedKey": "<base64 of the 32-byte read key>"
}
```
