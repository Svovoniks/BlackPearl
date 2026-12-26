# BlackPearl for GPUI

This is a development preview of the Rust desktop app for Windows x64 and Linux. The WPF app remains the reference for appearance, behavior and the library format. The preview has its own profile. Keep the original app and library in place.

## Try a portable Windows build

Extract the entire archive to a writable folder and open `blackpearl.exe`. Leave `ffmpeg.exe`, `ffprobe.exe` and `libmpv-2.dll` beside it. The preview stores data in `%LOCALAPPDATA%\BlackPearl-GPUI-preview`. A graphics driver with the Vulkan runtime is required by some Windows media builds. The portable preview registers no installer or media file associations. Keep the extracted folder in place while using the optional background features below.

A regular Linux launch uses `$XDG_DATA_HOME/BlackPearl-GPUI-preview`, defaulting to `~/.local/share/BlackPearl-GPUI-preview`. A media path can be supplied as the sole positional argument. The executable accepts `--data-dir DIRECTORY` or `BLACKPEARL_GPUI_DATA` to select a separate profile. Never use an installed app's live directory for migration tests. Development launches use their own location as described below.

## Copy a Windows library

Close the original app and work from a backup of its data directory. The import command creates a new profile, copies the media database and artwork, then exits without opening a window. The destination must be new and its parent directory must already exist. This example maps a Windows drive folder to its Linux mount.

```sh
./blackpearl --import-library "/mnt/backup/BlackPearl" --data-dir "$HOME/BlackPearl-test" --map-folder 'D:\Movies' '/mnt/videos'
./blackpearl --data-dir "$HOME/BlackPearl-test"
```

Repeat `--map-folder OLD NEW` for each moved media folder or custom Windows profile path. The longest matching folder wins. Unmapped Windows drives remain offline on Linux. Watch positions, queues and item IDs travel with the database. Plug-in programs, credentials, device identities, background registrations and diagnostics remain on the original machine. The import copies neither videos nor subtitle files. After opening the new profile, commands such as Export NFO write beside the mapped video. For tests use a separate media directory with generated videos.

## Background features

The normal preview profile can check followed shows while the window is closed. Enabling auto-download or following a show sets up an hourly task for the current user. Windows uses Task Scheduler and a preview-specific notification identity and link scheme. Linux uses a systemd user timer, `notify-send` with action support and the configured XDG desktop folder. Review pauses the countdown for those episodes and opens Downloads. Turn off the feature in Downloads before moving or removing the portable build.

A paired phone can keep accessing the library after the last window closes if enabled in Profile. Sign-in is a separate opt-in. The Linux phone host needs a tray that supports StatusNotifierItem. The background host polls for folder changes and cannot use a personal metadata key stored through the main window. Turn off background access and sign-in before deleting the executable. Launches from the Cargo target directory, the development script and custom profiles skip system registration and background hosting.

## Room and phone connections

The room service supplies the connection options. If it advertises TURN over TLS or TCP, the app can use that relay on networks where UDP is blocked. It prefers TLS and port 443. Direct connections and the preferred UDP relay remain available by default. The bridge listens on loopback for the lifetime of each peer connection. It requires no inbound firewall exception.

For diagnostics, `BLACKPEARL_TURN_TLS=off` disables the bridge. With `BLACKPEARL_TURN_TLS=only`, a configured stream relay replaces the UDP relay options. To exercise it even when peers can connect directly, the local test server also forces relaying.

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

## Installers and diagnostics

The installer builders use the version from `Directory.Build.props`. Use `scripts/installer-gpui-windows.ps1 -MediaDirectory <media-folder> -Compiler <path-to-ISCC.exe>` with Inno Setup 7, or `bash scripts/installer-gpui-linux.sh <executable> <media-folder>`. The install paths are `%LOCALAPPDATA%\Programs\BlackPearl-GPUI` and `~/.local/opt/BlackPearl-GPUI`. The Linux installer accepts `--no-launch`. The installed release build checks for matching GPUI installers, prompts before installation and verifies the published file size and SHA-256. Development, portable and custom-profile launches leave updates disabled. The WPF installer cannot update this app.

The app rotates local event logs under `logs/diagnostics.jsonl` in the active profile. Local builds have no default reporting endpoint. A release can set `BLACKPEARL_DESKTOP_SENTRY_DSN` at build time or a test environment can set `BLACKPEARL_SENTRY_DSN` at launch. Updates & about controls reporting, recent activity and optional unmatched filenames. Filenames require explicit opt-in. When testing on a scratch profile, leave both variables unset. For builds with provider credentials, `BLACKPEARL_TMDB_KEY_FILE` and `BLACKPEARL_OPENSUBTITLES_KEY_FILE` point to key files at compile time.

## Verification

Run the normal Cargo tests plus the opt-in decoder test with libmpv and FFmpeg installed. The room conversion test `synthetic_movie_prefetches_then_goes_idle_and_cancels` generates its own local video and verifies the 75-segment read-ahead window, seeking and cancellation.

```sh
cargo test --locked --manifest-path src/BlackPearl.Gpui/Cargo.toml player::native::tests::decodes_seeks_and_resizes -- --exact --ignored
bash scripts/check-gpui-linux.sh
```

With Python 3 and the .NET 10 SDK installed, run `python3 scripts/check-gpui-interop.py` from the repository root. It builds the original .NET room server, the desktop core and the phone simulator. It uses temporary profiles, a server on loopback and synthetic media. The checks cover importing and editing a desktop library and reopening it in .NET, room streaming in both directions, shared browsing, queue and subtitle transfer, role changes, pairing and phone playback commands. No phone hardware or external relay is involved. For a local NuGet cache use `--source <package-directory>`.

Repeat with `--turnserver /path/to/turnserver` to exercise these flows over TCP using a temporary loopback-only coturn process. This check uses a fresh shared secret and leaves the installed server configuration alone. The regular Rust tests separately exercise authenticated TURN over TLS against a local server with a temporary test certificate.

The Linux interaction check also needs Xvfb, xauth, xcompmgr, xdotool, Python 3 and FFmpeg with x11grab and libx264. It uses real input and isolated data, captures screens at 100%, 125%, 150% and 175%, and verifies SQLite state after navigation and paused seeks. A synthetic shared library exercises guest search, movie and episode details, artwork and queue edits with a disconnected host. The fixture is available only in debug builds launched with a separate development profile. Inspect the screenshots under the printed scratch directory. The checks cannot establish visual identity with WPF.

For reference captures in the Windows migration worktree, use `./scripts/render-wpf-reference.ps1`. Its `-Plan` switch prints the eight size and scale combinations without launching WPF. A regular run makes a new scratch copy and writes PNGs, clipping diagnostics and a source revision to a private folder under `artifacts`. Leave these files out of version control.

For a single manual capture on Windows, create a fresh scratch library using `scripts/scratch-library.ps1`. Set `BLACKPEARL_DATA` only for the WPF checks, pointing at the copy. Run the following for each scale and repeat with a short window. Use a separate untouched copy for the GPUI comparison. The Windows screenshots and databases are private and must stay outside version control.

```powershell
dotnet run --project tests/BlackPearl.DesktopChecks -c Release -- --render-screens <output-folder> 1280 850 --scale 1.5
```

## Limits of this preview

- Windows testing at 100% scaling includes empty and synthetic libraries and a silent H.264 clip. Welcome, Home, Library, Queues, Folders and Playback have WPF reference captures. Real collections, other scales and themes still need direct comparison. Both platforms use the WPF font families when available. Fallback fonts and icons, animated artwork, button shading, motion, menus and player chrome can differ from WPF.
- The library supports the desktop database format. Historical repairs, provider matching, metadata expiry and real library round trips still need comparison. A keyless preview cannot reproduce the shipped app's TMDB and OpenSubtitles results. Avoid refreshing a copied collection without the intended credentials.
- The port includes local playback, queues, watch rooms, voice, phone control and plug-in workflows. Speech recognition uses the same Tiny model through whisper.cpp. Picture subtitle extraction and voice processing still have platform differences. The desktop core and phone simulator have local interoperability checks. Two interactive clients across separate networks, phone devices, audio hardware, cloud provider logins and downloads still need end-to-end testing.
- Background phone hosting, hourly checks, notification actions, production crash reporting and updates from a published GPUI release still need live verification. The current targets are Windows and Linux x64.
