#Requires -Version 7.0
# Run on Windows x64 with Python 3, 7-Zip, CMake, Visual Studio C++ tools
# and Rust (MSVC). Cache only the downloaded archives under .tools/language
# and .tools/gpui-downloads. Every cached input is checked before use.
[CmdletBinding()]
param([string]$MediaDirectory = '.tools/gpui-media')

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Save-MediaDownload([string]$Uri, [string]$ContentsUri, [string]$Path) {
    # As in prepare-gpui-language.py, alternate raw GitHub with its Contents
    # API for pinned files. Release archives always use their original host.
    $delays = 2, 4, 8, 16
    for ($attempt = 0; $attempt -le $delays.Count; $attempt++) {
        $useApi = $ContentsUri -and $attempt % 2 -eq 1
        $url = if ($useApi) { $ContentsUri } else { $Uri }
        $headers = if ($useApi) { @{ Accept = 'application/vnd.github.raw+json' } } else { @{} }
        Write-Host "Downloading $url"
        try {
            Invoke-WebRequest -Uri $url -Headers $headers -OutFile $Path -TimeoutSec 120
            return
        } catch [Net.Http.HttpRequestException], [OperationCanceledException], [TimeoutException], [IO.IOException], [AggregateException] {
            # PowerShell can wrap a truncated response in AggregateException.
            if ($attempt -eq $delays.Count) { throw }
            if ($_.Exception -is [Microsoft.PowerShell.Commands.HttpResponseException]) {
                $status = [int]$_.Exception.Response.StatusCode
                # GitHub may rate-limit anonymous API requests with a 403.
                if ($status -notin 408, 429, 500, 502, 503, 504 -and !($useApi -and $status -eq 403)) { throw }
            }
            [IO.File]::Delete($Path)
            $delay = $delays[$attempt]
            Write-Warning "$($_.Exception.Message) Retrying in ${delay}s."
            Start-Sleep -Seconds $delay
        }
    }
}

function Get-VerifiedInput([string]$Uri, [string]$SHA256, [string]$ContentsUri) {
    $file = Join-Path $cache ($Uri.Split('/')[-1])
    if (!(Test-Path -LiteralPath $file)) {
        $download = "$file.$([guid]::NewGuid()).partial"
        try {
            Save-MediaDownload $Uri $ContentsUri $download
            if ((Get-FileHash -LiteralPath $download).Hash -ne $SHA256) { throw "Unexpected download: $Uri" }
            [IO.File]::Move($download, $file)
        } finally {
            [IO.File]::Delete($download)
        }
    }
    if ((Get-FileHash -LiteralPath $file).Hash -ne $SHA256) { throw "Unexpected SHA-256 for $file" }
    return $file
}

function Expand-MediaFiles([string]$Archive, [string[]]$Members) {
    & 7z e -y "-o$stage" $Archive @Members
    if ($LASTEXITCODE) { throw "Could not unpack $Archive" }
}

if ($MyInvocation.InvocationName -eq '.') { return }

$root = Split-Path -Parent $PSScriptRoot
$cache = [IO.Directory]::CreateDirectory((Join-Path $root '.tools/gpui-downloads')).FullName
$sources = Join-Path $root '.tools/language'
$media = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($MediaDirectory)
if (Test-Path -LiteralPath $media) { throw "Choose a fresh media directory: $media" }

# Use a fresh build directory. A rejected hash or a failed compiler must not
# leave a mixture of old and new executables at the requested destination.
$work = Join-Path (Split-Path -Parent $media) ".gpui-$([guid]::NewGuid().ToString('N').Substring(0,10))"
$stage = [IO.Directory]::CreateDirectory((Join-Path $work 'media')).FullName
try {
    $mpv = Get-VerifiedInput 'https://github.com/shinchiro/mpv-winbuild-cmake/releases/download/20261210/mpv-dev-x86_64-20261210-git-afd386480c.7z' '9f7cb0c52e4e1297aa5ab2e33fe59273b81646a8d93b9361042d8d4c875d3af5'
    Expand-MediaFiles $mpv @('libmpv-2.dll')
    # The development archive only contains the binary and C headers.
    $revision = 'afd386480c'
    $source = "https://raw.githubusercontent.com/mpv-player/mpv/$revision"
    $notices = @{
        'Copyright'    = 'bfe9ee4cceabcb8ecbfadf208d04156f73d801e6a57369a5606bb8341e204a23'
        'LICENSE.GPL'  = 'edaef632cbb643e4e7a221717a6c441a4c1a7c918e6e4d56debc3d8739b233f6'
        'LICENSE.LGPL' = '72b672113d642cbb8ef5dcc76938db801983c56e50b1400ab930f1a64d6dc8d9'
    }
    foreach ($name in $notices.Keys) {
        $api = "https://api.github.com/repos/mpv-player/mpv/contents/${name}?ref=$revision"
        $file = Get-VerifiedInput "$source/$name" $notices[$name] $api
        Copy-Item -LiteralPath $file -Destination "$stage/NOTICE-mpv-$name.txt"
    }

    # libmpv imports vulkan-1.dll at load time, even for software rendering.
    # Ship only the official x64 loader beside the app. No driver or system changes.
    $vulkan = Get-VerifiedInput 'https://sdk.lunarg.com/sdk/download/1.4.341.0/windows/vulkan-runtime-components.zip' '20571dcc8292b80a47d68bbbfa4094d87044041f50f4e2e1f326a01e3732b226'
    Expand-MediaFiles $vulkan @('VulkanRT-X64-1.4.341.0-Components/x64/vulkan-1.dll', 'VulkanRT-X64-1.4.341.0-Components/VulkanRT-License.txt')
    Rename-Item -LiteralPath "$stage/VulkanRT-License.txt" -NewName 'LICENSE-VulkanRT.txt'

    $ffmpeg = Get-VerifiedInput 'https://github.com/GyanD/codexffmpeg/releases/download/9.1/ffmpeg-9.1-essentials_build.7z' '835b9a733445ba7a56a37a26cf7bde84e2f3ce7da2a8ec984276bb2abb1b922c'
    Expand-MediaFiles $ffmpeg @('ffmpeg-9.1-essentials_build/bin/ffmpeg.exe', 'ffmpeg-9.1-essentials_build/bin/ffprobe.exe', 'ffmpeg-9.1-essentials_build/LICENSE')
    Rename-Item -LiteralPath "$stage/LICENSE" -NewName 'LICENSE-FFmpeg.txt'

    foreach ($mode in '', '--voice', '--helpers') {
        $options = @($mode | Where-Object { $_ })
        & python "$PSScriptRoot/prepare-gpui-language.py" windows $stage --cache $sources @options
        if ($LASTEXITCODE) { throw "Could not prepare language or voice components $mode" }
    }
    foreach ($archive in 'rnnoise-0.2', 'whisper.cpp-1.7.6') {
        & tar -xzf "$sources/$archive.tar.gz" -C $work
        if ($LASTEXITCODE) { throw "Could not unpack $archive sources" }
    }

    # Use the portable x64 CPU baseline even when CI happens to support AVX2.
    & cmake -S "$work/whisper.cpp-1.7.6" -B "$work/build" -A x64 `
        "-DCMAKE_RUNTIME_OUTPUT_DIRECTORY_RELEASE:PATH=$work/bin" `
        -DBUILD_SHARED_LIBS=OFF -DWHISPER_BUILD_TESTS=OFF -DWHISPER_BUILD_SERVER=OFF `
        -DGGML_NATIVE=OFF -DGGML_OPENMP=OFF -DGGML_SSE42=OFF -DGGML_AVX=OFF `
        -DGGML_AVX2=OFF -DGGML_FMA=OFF -DGGML_F16C=OFF -DGGML_BMI2=OFF
    if ($LASTEXITCODE) { throw 'Whisper configuration failed' }
    & cmake --build "$work/build" --config Release --parallel 4 --target whisper-cli
    if ($LASTEXITCODE) { throw 'Whisper compilation failed' }
    Copy-Item -LiteralPath "$work/bin/whisper-cli.exe" -Destination $stage

    & "$root/src/native/rnnoise/build.cmd" "$work/rnnoise-0.2" "$work/rnnoise"
    if ($LASTEXITCODE) { throw 'RNNoise compilation failed' }
    Copy-Item -LiteralPath "$work/rnnoise/rnnoise.dll" -Destination $stage
    & cargo build --locked --release --manifest-path "$root/src/native/deepfilter/Cargo.toml" --target-dir "$work/df"
    if ($LASTEXITCODE) { throw 'DeepFilter compilation failed' }
    Copy-Item -LiteralPath "$work/df/release/deepfilter.dll" -Destination $stage
    [IO.Directory]::Move($stage, $media)
    Write-Host "Prepared Windows x64 media in $media"
} finally {
    Remove-Item -LiteralPath $work -Force -Recurse
}
