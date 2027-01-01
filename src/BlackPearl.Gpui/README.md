# BlackPearl for GPUI

The stable Windows and Linux x64 builds use Rust, GPUI and libmpv. The default Cargo build remains an isolated development preview.

## Upgrading Windows

Use the regular BlackPearl installer. The stable app opens the existing `%LOCALAPPDATA%\BlackPearl` profile, falling back to `%LOCALAPPDATA%\Watchroom` if only that location has a library. It continues to use the same Windows account entries for TMDB and OpenSubtitles. Existing phone pairings and the background task belong to the same profile.

Before upgrading a WPF database, the app verifies a SQLite snapshot of the media records, queues, playback positions and settings, including changes committed to the write-ahead log. The latest snapshot is `library-before-rust-v1.db`. If you retry an interrupted upgrade or restore a WPF database, the app saves any differing earlier snapshot as `library-before-rust-v1-previous-<id>.db` before replacing it. A failed backup stops startup before any schema changes. Downloaded metadata in all recovery copies follows the same expiry policy as the library.

Keep a separate backup of artwork and personal media. To recover, close the app and phone host, back up the entire current profile including any SQLite sidecars, and restore the chosen snapshot as `library.db` in a copy without stale `library.db-wal` or `library.db-shm` files. Test the copy before replacing any live data.

## Linux

The stable profile is `$XDG_DATA_HOME/BlackPearl` or `~/.local/share/BlackPearl`. Both Linux installers use this profile and support in-app update checks. Choose one installation method. The release workflow builds on Ubuntu 24.04 with a maximum glibc requirement of 2.39.

The Debian package installs the `blackpearl` command and desktop entry. Versions through 0.3.200 need a manual upgrade to a build with Debian update support. After that, **Update** downloads and verifies a new `.deb` and opens it with the system handler. Confirm the upgrade there and restart BlackPearl. If your desktop opens an archive viewer or has no package installer, click **Show package**, open a terminal in that folder and run `sudo apt install ./blackpearl_VERSION_amd64.deb` with the downloaded filename.

The per-user installer places BlackPearl in `~/.local/opt/BlackPearl`. Its updater uses the `.run` installer and restarts BlackPearl automatically.

## Building stable packages

Run commands from the repository root. Use a clean build directory and a new media directory. Release builds source their version from `Directory.Build.props`. The release workflow requires the TMDB application key and uses the configured OpenSubtitles key and crash-reporting DSN. Never refresh or rescan a personal library in a keyless build.

On Windows, use PowerShell 7, Python 3, 7-Zip, CMake, Rust MSVC, the Windows SDK, Visual Studio C++ tools and .NET 10.

```powershell
./scripts/prepare-gpui-windows.ps1 -MediaDirectory .tools/gpui-media
./scripts/build-stable-desktop.ps1 -RequireProviders
./scripts/package-gpui-windows.ps1 -MediaDirectory .tools/gpui-media -StageDirectory artifacts/BlackPearl
./scripts/package.ps1 -SkipPublish -RustDesktop
```

On Linux, install the dependencies listed in the Linux job of [the build workflow](../../.github/workflows/build.yml). The following packages use the same executable and native libraries.

```sh
bash scripts/prepare-gpui-linux.sh .tools/linux-media
pwsh -NoProfile ./scripts/build-stable-desktop.ps1 -RequireProviders
bash scripts/release-gpui-linux.sh src/BlackPearl.Gpui/target/release/blackpearl .tools/linux-media artifacts
```

`--check-install` tests a packaged release's decoder and media tools without opening a profile. Development launches, Cargo target directories and explicit test data paths isolate development from the normal profile. The offline import below is intended for a different computer or disk layout. A normal Windows update uses the existing profile directly.

## Try a development preview on Windows

Extract the entire archive to a writable folder and open `blackpearl.exe`. Leave `ffmpeg.exe`, `ffprobe.exe` and `libmpv-2.dll` beside it. The preview stores data in `%LOCALAPPDATA%\BlackPearl-GPUI-preview`. A graphics driver with the Vulkan runtime is required by some Windows media builds. The portable preview registers no installer or media file associations. Keep the extracted folder in place while using the optional background features below.

A Linux development preview uses `$XDG_DATA_HOME/BlackPearl-GPUI-preview`, defaulting to `~/.local/share/BlackPearl-GPUI-preview`. A media path can be supplied as the sole positional argument. The executable accepts `--data-dir DIRECTORY` or `BLACKPEARL_GPUI_DATA` to select a separate profile. Never use an installed app's live directory for migration tests. Development launches use their own location as described below.

## Copy a Windows library

Close the original app and work from a backup of its data directory. The import command creates a new profile, copies the media database and artwork, then exits without opening a window. The destination must be new and its parent directory must already exist. This example maps a Windows drive folder to its Linux mount.

```sh
./blackpearl --import-library "/mnt/backup/BlackPearl" --data-dir "$HOME/BlackPearl-test" --map-folder 'D:\Movies' '/mnt/videos'
./blackpearl --data-dir "$HOME/BlackPearl-test"
```

Repeat `--map-folder OLD NEW` for each moved media folder or custom Windows profile path. The longest matching folder wins. Unmapped Windows drives remain offline on Linux. Watch positions, queues and item IDs travel with the database. Plug-in programs, credentials, device identities, background registrations and diagnostics remain on the original machine. The import copies neither videos nor subtitle files. After opening the new profile, commands such as Export NFO write beside the mapped video. For tests use a separate media directory with generated videos.

## Background features

The normal preview profile can check followed shows while the window is closed. Enabling auto-download or following a show sets up an hourly task for the current user. Windows uses Task Scheduler and a preview-specific notification identity and link scheme. Linux uses a systemd user timer, `notify-send` with action support and the configured XDG desktop folder. Review pauses the countdown for those episodes and opens Downloads. Turn off the feature in Downloads before moving or removing the portable build.

A paired phone can keep accessing the library after the last window closes if enabled in Profile. Sign-in is a separate opt-in. The Linux phone host needs a tray that supports StatusNotifierItem. The window and the background host watch library folders for changes and rescan after three quiet seconds. They check for reconnected folders every 30 seconds. On Linux, the background host cannot use a personal metadata key stored through the main window. Turn off background access and sign-in before deleting the executable. Launches from the Cargo target directory, the development script and custom profiles skip system registration and background hosting.

## Room and phone connections

The room service supplies the connection options. If it advertises TURN over TLS or TCP, the app can use that relay on networks where UDP is blocked. It prefers TLS and port 443. Direct connections and the preferred UDP relay remain available by default. The bridge listens on loopback for the lifetime of each peer connection. It requires no inbound firewall exception.

For diagnostics, `BLACKPEARL_TURN_TLS=off` disables the bridge. With `BLACKPEARL_TURN_TLS=only`, a configured stream relay replaces the UDP relay options. To exercise it even when peers can connect directly, the local test server also forces relaying.

### Samsung TV

On Windows and Linux, enable **Settings → Profile → Phone remote**. Use the address in **Samsung TV** on the television, then enter its pairing code on the PC. To let a paired phone manage TVs at home, enable that permission beside the phone. The permission beside a TV covers manual edits to watched status, Continue watching and online subtitle downloads. On a compatible TV, use **Subtitles → Search online** during playback or the subtitle icon on the video page. The PC handles OpenSubtitles.com searches, account access and saving. Downloads use the PC’s daily allowance. Open the main app on Linux to use a personal account. Playback progress is saved automatically.

TV playback needs FFmpeg with H.264 and AAC encoding. The PC converts video even on a fast home network. If conversion fails, check the FFmpeg installation and free disk space. Remote TV access requires a direct home-network connection. For development testing, `dev-launch.ps1 -Gpui` defaults to loopback and `-PhoneLan` explicitly enables the network listener.

On a stable Windows build, open **Settings → Profile → Paired phones and TVs** and choose **Manage TV** to [set up local signing](../../PHONE-REMOTE.md#local-samsung-tv-signing-experimental). Then choose **Check for TV update**. Windows includes the installer and needs no separate SDK. Linux and development builds can pair and play without installing TV updates.

## Build from the repository root

Use stable Rust with Cargo, a C/C++ toolchain, CMake and PowerShell 7. The manifest pins GPUI and gpui_platform to 0.3.0. On Windows, install the Windows SDK, resource compiler and Visual Studio C++ build tools. On Linux, install pkg-config, ALSA, Opus, X11/XCB, Wayland and xkbcommon development packages, Vulkan drivers and Noto Sans and Noto Serif. The app builds its own SQLite.

### Windows rendering

Native Windows builds compile the Direct3D shaders with the SDK's `fxc.exe`. For a cross-build, copy the 16 `.cso` files from the matching native build's `target/debug/build/gpui_renderer_d3d11-*/out` directory and set `GPUI_SHADERS_DIR` to their absolute directory on the build host. Regenerate them whenever the renderer's HLSL changes. The build checks the bytecode headers and sizes because GPUI 0.3.0 can otherwise link a debug executable with empty shaders that never opens a window.

Verify a Windows package on a Windows desktop with `./scripts/dev-launch.ps1 -Gpui -Exe <extracted-executable> -Scratch`. Check that the launcher reports a frame and that the window responds to clicks. A cross-build alone does not exercise the graphics driver.

### Media and build commands

Playback uses libmpv 2 with the software rendering API. On Linux the loader looks for `libmpv.so.2`. On Windows use `libmpv-2.dll` or `mpv-2.dll` beside the executable. Install FFmpeg and ffprobe for file technical details, track discovery, conversions and subtitle detection. They may be placed beside the executable, under its `ffmpeg` directory, or on PATH. For offline language detection on untagged audio, place whisper.cpp 1.7.6's `whisper-cli` beside the application and the desktop project's pinned multilingual `ggml-tiny-q5_1.bin` under `Models`. Optional Tesseract with trained language data enables recognition of image subtitles. System credential storage is needed for saved provider accounts.

```sh
cargo build --locked --manifest-path src/BlackPearl.Gpui/Cargo.toml
cargo test --locked --manifest-path src/BlackPearl.Gpui/Cargo.toml
pwsh -NoProfile ./scripts/dev-launch.ps1 -Gpui
```

The launcher uses `.tools/gpui-dev-data` by default, waits for a rendered frame and only closes a preview started from the same executable. Use `-Stop` to close it. On Windows use `-Gpui -Scratch` to make an independent copy of the usual library with the existing .NET copy tool. On Linux that switch creates an empty temporary profile. Use `-Data` to reopen a test copy. Media paths may still reference original files. Use generated clips to test anything that writes beside a video. Development launches disable follow timers, automatic updates and LAN exposure.

The portable packaging helpers accept x64 media binaries and license notices for local testing. Use trusted builds. Windows needs the three media files listed above. To bundle speech detection, include `whisper-cli` (with the Windows extension where applicable), `ggml-tiny-q5_1.bin` and `LICENSE-whisper-cpp.txt` in the same media folder. Linux uses the system libmpv, FFmpeg and ffprobe.

For Ubuntu 24.04 compatibility, build the app, Whisper and DeepFilterNet on that distribution or link against its libraries. Set `BLACKPEARL_MAX_GLIBC=2.39` when packaging to reject newer requirements. The Linux packager uses `readelf` from binutils and records the highest glibc version required by the app and all bundled native components in `minimum-glibc.txt`. Check the installed version with `getconf GNU_LIBC_VERSION`. The installer leaves the previous app in place when it detects an older runtime.

```powershell
./scripts/package-gpui-windows.ps1 -MediaDirectory <media-folder> -Exe <path-to-blackpearl.exe>
```

```sh
bash scripts/package-gpui-linux.sh src/BlackPearl.Gpui/target/debug/blackpearl <media-folder>
```

## Language and voice components

Run `python3 scripts/prepare-gpui-language.py linux <media-folder>` or use `windows` for Windows x64. The helper verifies the desktop project's CLD3 and Tesseract packages and the twelve script models before removing each model's LSTM word list. It caches the downloads in `.tools/language`. The Windows package includes the Tesseract command and its DLLs. Linux needs the system Tesseract command. With no pinned CLD3 library next to the executable, development builds use whatlang. Set `BLACKPEARL_TEST_CLD3` to the absolute path of the pinned library for native detector tests.

Run the preparation command a second time with `--voice` to stage the pinned WebRTC echo canceller, Silero speech model and ONNX Runtime. The packagers also recognize `rnnoise.dll` and `deepfilter.dll` on Windows, or `librnnoise.so` and `libdeepfilter.so` on Linux. Build the desktop project's pinned RNNoise 0.2 sources with `src/native/rnnoise/build.cmd` on Windows or the upstream shared-library build on Linux. For DeepFilterNet use `cargo build --release --locked --manifest-path src/native/deepfilter/Cargo.toml`. Copy the resulting libraries into the media folder before packaging. The app uses portable processing if the native filters are unavailable.

### My Camera viewer and keyboard shortcuts

Open a photo or video in My Camera. Under **Scroll**, choose **Zoom** (default) to zoom around the pointer or **Browse** to step through photos and videos in grid order. The viewer remembers this choice. In either mode, pinch to zoom, double-click to zoom or fit, and drag to pan. Use **+**, **−**, **0** (fit), **1** (one display pixel per decoded photo pixel, or 100% on video), **F** (fullscreen) and **←** or **→** to step. The viewer decodes previews up to 3840 × 2160.

Open **Info** (**I**) to inspect the original file, copy its path or show it in the file manager. The panel reads photo EXIF and video metadata locally on demand. Fields depend on what the file contains.

Valid EXIF GPS pairs and signed decimal ISO 6709 video coordinates show a street map when scrolled into view. BlackPearl fetches visible OpenStreetMap tiles and draws the marker locally. The profile's `camera-map-tiles.db` caches up to 512 tiles without file associations. Click the preview to enlarge it. Drag or use the arrow keys to pan. Pinch on a trackpad or use the wheel to zoom around the pointer. Use **+** and **−** to zoom around the center, **0** to center the marker and **Esc** to close. The **↗** button in either view opens the recorded location on OpenStreetMap.

For a video, press **Space** to pause or resume, drag the timeline, use **↑** or **↓** to seek ten seconds, or press **M** to toggle sound. Choose **Slideshow** from either viewer or press **Space** on a photo. Slideshows keep their simpler controls and start videos from the beginning.

All text fields use the same editing shortcuts. On KDE Plasma, BlackPearl follows changes to the standard shortcuts for clipboard actions, selection, undo and redo, word movement and deletion, line navigation, and Clear. **Ctrl+U** clears the field on KDE and deletes to the start elsewhere. **Ctrl+K** deletes to the end. Masked fields keep no undo history.

On Linux, you can add fallback shortcuts to `shortcuts.conf` in the BlackPearl data directory. For example, to clear a field with **Alt+Backspace**, use the following lines. Explicit KDE shortcuts take priority, including shortcuts you have disabled. Changes apply while the app is open.

```ini
[Shortcuts]
Clear=Alt+Backspace
```

### Optional My Camera search

The desktop downloads [CLIP ViT-B/32 vision weights](https://huggingface.co/Xenova/clip-vit-base-patch32) (MIT) and the [multilingual Sentence Transformers text encoder](https://huggingface.co/sentence-transformers/clip-ViT-B-32-multilingual-v1) (Apache 2.0) only when requested in Settings. The 228 MB download is verified against pinned hashes. The app uses the ONNX Runtime staged for voice processing. For a development build, place that runtime beside the executable.

The weights and SQLite index live under `camera-search-v1` in the profile. The index stores camera IDs, sample times and embeddings separately from the movie library. Existing downloads work offline. On refresh the app converts version 3 and 4 indexes in one transaction, retaining each timestamp and all five CLIP views. Older two-model installs keep their unused files until **Remove model** clears them.

Filename search matches whole words while typing and preserves literal searches for camera IDs, numbers and extensions. If no filename matches, My Camera offers up to three English or Russian completions for a final word of three or more letters. It prioritizes common photo subjects, then dictionary frequency. The highlighted completion drives filename and description search immediately. Press **Tab** in the search box to accept the highlighted completion, or click any suggestion. **Shift+Tab** still moves focus backward. A spelling correction under **Did you mean** leaves the original search in place until you accept it. The dictionaries are bundled independently of the optional model. Rebuild them with `python3 scripts/camera-search/spelling.py` from the repository root.

The **Min. confidence** picker saves a single percentage in the camera preferences. It filters visual matches across all languages and subjects, including video scenes. Filename results bypass this filter. The text query blends the literal description (40%) and a photo prompt (60%), then subtracts a generic description. The score for each frame blends the combined whole and center view (40%) with the best of that view and the four quadrants (60%). The highest-scoring frame represents a video. A logistic fit on labelled examples estimates confidence using the score, the gap to the best file, the gallery’s lower quartile and the query’s projection onto the generic description. The penalty for trailing the top result fades when the lower quartile approaches zero, so a standout file is less likely to hide other good matches in a similar album. The estimate is approximate and can change with the gallery. Short people queries still expand to contrasting descriptions. No term supplies its own cutoff. Changing the minimum only filters the ranking, so it never requires another model download or reindex.

The regular test suite runs without downloading model files. To exercise the pinned models, stage the runtime beside the test binary and set `BLACKPEARL_TEST_CAMERA_MODEL` to a scratch profile. Run `cargo test --locked download_camera_model -- --ignored` once or use Settings in that profile. Set `BLACKPEARL_TEST_CAMERA_IMAGES` to the sample album and run `cargo test --locked camera_scores -- --ignored` to test retrieval, timestamps and index reuse.

For a labelled benchmark, use [the offline replay script](../../scripts/camera-search/benchmark.py) with a fixture containing `cases.json` and one directory per album under `corpus`. Supply a results file to score an existing run or add `--profile <scratch-model-profile> --binary <unit-test-executable>` to create new results. Set `BLACKPEARL_BENCHMARK_BOOST=1` to measure the **Speed up** option on the same albums. Use `--final` to score the separate `final.json` fixture. Set `BLACKPEARL_BENCHMARK_MODE` to a whole percentage from 1 to 100 for a particular cutoff. The aliases `balanced` and `broad` select 25% and 15% respectively. The [pooled runner](../../scripts/camera-search/pooled.py) repeats positive description tests with all four albums combined.

The sample album uses the scikit-image 0.24 data files `astronaut.png`, `brick.png`, `camera.png`, `chelsea.png`, `clock_motion.png`, `coffee.png`, `coins.png`, `grass.png`, `gravel.png`, `horse.png`, `hubble_deep_field.jpg`, `moon.png`, `motorcycle_left.png`, `page.png`, `retina.jpg` and `rocket.jpg`, plus PyTorch Hub’s `dog.jpg` and Wikimedia Commons’ `RaindropsOnWindow.jpg` saved as `rain.jpg`. Include a 12-second, 640×360 video with four seconds each of the coffee, rain and dog images in that order. Keep the album and model files outside the repository.

## Installers and diagnostics

The separate preview installer builders use the version from `Directory.Build.props`. Use `scripts/installer-gpui-windows.ps1 -MediaDirectory <media-folder> -Compiler <path-to-ISCC.exe>` with Inno Setup 7, or `bash scripts/installer-gpui-linux.sh <executable> <media-folder>`. The install paths are `%LOCALAPPDATA%\Programs\BlackPearl-GPUI` and `~/.local/opt/BlackPearl-GPUI`. The Linux installer accepts `--no-launch`. The installed release build checks for matching GPUI installers, prompts before installation and verifies the published file size and SHA-256. Development, portable and custom-profile launches leave updates disabled. These preview installations have a separate update channel from the stable desktop.

The app rotates local event logs under `logs/diagnostics.jsonl` in the active profile. Local builds have no default reporting endpoint. A release can set `BLACKPEARL_DESKTOP_SENTRY_DSN` at build time or a test environment can set `BLACKPEARL_SENTRY_DSN` at launch. Updates & about controls reporting, recent activity and optional unmatched filenames. Filenames require explicit opt-in. When testing on a scratch profile, leave both variables unset. For builds with provider credentials, `BLACKPEARL_TMDB_KEY_FILE` and `BLACKPEARL_OPENSUBTITLES_KEY_FILE` point to key files at compile time.

## Verification

Run the normal Cargo tests plus the opt-in decoder test with libmpv and FFmpeg installed. The room conversion test `synthetic_movie_prefetches_then_goes_idle_and_cancels` generates its own local video and verifies the 75-segment read-ahead window, seeking and cancellation.

```sh
cargo test --locked --manifest-path src/BlackPearl.Gpui/Cargo.toml player::native::tests::decodes_seeks_and_resizes -- --exact --ignored
bash scripts/check-gpui-linux.sh
```

With Python 3 and the .NET 10 SDK installed, run `python3 scripts/check-gpui-interop.py` from the repository root. It builds the original .NET room server, the desktop core and the phone simulator. It uses temporary profiles, a server on loopback and synthetic media. The checks cover importing and editing a desktop library and reopening it in .NET, room streaming in both directions, shared browsing, queue and subtitle transfer, role changes, pairing and phone playback commands. No phone hardware or external relay is involved. For a local NuGet cache use `--source <package-directory>`.

Repeat with `--turnserver /path/to/turnserver` to exercise these flows over TCP using a temporary loopback-only coturn process. This check uses a fresh shared secret and leaves the installed server configuration alone. The regular Rust tests separately exercise authenticated TURN over TLS against a local server with a temporary test certificate.

The Linux interaction check also needs Xvfb, xauth, xcompmgr, xdotool, xprop, Python 3 and FFmpeg with x11grab and libx264. To check keyboard focus after indexing on a multicore machine, set `BLACKPEARL_TEST_CAMERA_MODEL` to a scratch profile with the pinned models and stage `libonnxruntime.so` beside the debug app. It uses real input and isolated data, captures screens at 100%, 125%, 150% and 175%, and verifies SQLite state after navigation and paused seeks. A synthetic shared library exercises guest search, movie and episode details, artwork and queue edits with a disconnected host. The fixture is available only in debug builds launched with a separate development profile. Inspect the screenshots under the printed scratch directory. The checks cannot establish visual identity with WPF.

For reference captures in the Windows migration worktree, use `./scripts/render-wpf-reference.ps1`. Its `-Plan` switch prints the eight size and scale combinations without launching WPF. A regular run makes a new scratch copy and writes PNGs, clipping diagnostics and a source revision to a private folder under `artifacts`. Leave these files out of version control.

For a single manual capture on Windows, create a fresh scratch library using `scripts/scratch-library.ps1`. Set `BLACKPEARL_DATA` only for the WPF checks, pointing at the copy. Run the following for each scale and repeat with a short window. Use a separate untouched copy for the GPUI comparison. The Windows screenshots and databases are private and must stay outside version control.

```powershell
dotnet run --project tests/BlackPearl.DesktopChecks -c Release -- --render-screens <output-folder> 1280 850 --scale 1.5
```

## What the checks cover

The local interoperability suite opens a scratch database created by the original desktop, checks the pre-upgrade snapshot, and verifies item IDs, artwork, queues, phone preferences and resume positions. It also checks an independent cross-machine import. Test the release installer separately. The Windows packaging job applies an update over the latest installed release in an isolated runner, compares every file and runs the packaged media checks.

Local checks use synthetic audio and simulated peers. Provider logins, physical microphones and speakers, notification actions, separate networks and the public update feed need their own verification. Font rendering, player controls and graphics support can vary by machine.
