#Requires -Version 7.0
# The portable archive accepts optional components. The stable installer and
# updater require a new directory with a complete, validated Windows payload.
[CmdletBinding(DefaultParameterSetName = 'Portable')]
param(
    [Parameter(Mandatory)][string]$MediaDirectory,
    [string]$Exe,
    [Parameter(ParameterSetName = 'Portable')][string]$Output,
    [Parameter(ParameterSetName = 'Stable', Mandatory)][string]$StageDirectory
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$project = Join-Path $root 'src/BlackPearl.Gpui'
$MediaDirectory = (Get-Item -LiteralPath $MediaDirectory).FullName
$paths = $ExecutionContext.SessionState.Path
$stable = $PSCmdlet.ParameterSetName -eq 'Stable'
if ($stable) {
    if (!$Exe) { $Exe = Join-Path $project 'target/release/blackpearl.exe' }
    $StageDirectory = $paths.GetUnresolvedProviderPathFromPSPath($StageDirectory)
    if (Test-Path -LiteralPath $StageDirectory) { throw "Choose a new staging directory: $StageDirectory" }
} else {
    if (!$Exe) { $Exe = Join-Path $project 'target/debug/blackpearl.exe' }
    if (!$Output) { $Output = Join-Path $root 'artifacts/BlackPearl-GPUI-win-x64.zip' }
    $Output = $paths.GetUnresolvedProviderPathFromPSPath($Output)
    if ([IO.Path]::GetExtension($Output) -ne '.zip') { throw 'Choose a .zip output file.' }
}
$Exe = (Get-Item -LiteralPath $Exe).FullName

function Test-WindowsX64([string]$Path) {
    $stream = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($stream.ReadUInt16() -ne 0x5A4D) { return $false }
        $stream.BaseStream.Position = 0x3c
        $stream.BaseStream.Position = $stream.ReadUInt32()
        return $stream.ReadUInt32() -eq 0x4550 -and $stream.ReadUInt16() -eq 0x8664
    } finally { $stream.Dispose() }
}

function Publish-TvInstaller([string]$Destination) {
    # The stable desktop and its windowless remote use this same, self-contained
    # transport. Neither the Tizen SDK nor a .NET runtime is required on the PC.
    $helper = Join-Path $root 'src/BlackPearl.TvInstall'
    & dotnet restore $helper --configfile (Join-Path $root 'NuGet.Config') --locked-mode
    if ($LASTEXITCODE) { throw 'TV installer restore failed.' }
    & dotnet publish $helper -c Release --no-restore -o $Destination
    if ($LASTEXITCODE -or !(Test-WindowsX64 (Join-Path $Destination 'BlackPearl.TvInstall.exe'))) {
        throw 'TV installer publish failed.'
    }
}

# -Exe can point at a binary built before the build.rs check. A cross-build
# with GPUI's placeholder shaders is a valid PE with no DXBC containers.
function Test-EmbeddedShaders([string]$Path) {
    $stream = [IO.File]::OpenRead($Path)
    try {
        $buffer = [byte[]]::new(1MB)
        $tail = ''
        while (($read = $stream.Read($buffer, 0, $buffer.Length)) -gt 0) {
            $chunk = $tail + [Text.Encoding]::Latin1.GetString($buffer, 0, $read)
            # Four-byte signature, 16-byte digest and container version 1.
            if ($chunk -cmatch '(?s)DXBC.{16}\x01\x00\x00\x00') { return $true }
            $tail = $chunk.Substring([Math]::Max(0, $chunk.Length - 23))
        }
        return $false
    } finally { $stream.Dispose() }
}

$files = [ordered]@{
    'libmpv-2.dll' = Join-Path $MediaDirectory 'libmpv-2.dll'
    'ffprobe.exe' = Join-Path $MediaDirectory 'ffprobe.exe'
    'ffmpeg.exe' = Join-Path $MediaDirectory 'ffmpeg.exe'
    'LICENSE-gpui' = Join-Path $project 'LICENSE-gpui'
    'Assets/NewEpisodes.ico' = Join-Path $root 'src/BlackPearl.Desktop/Assets/NewEpisodes.ico'
    'Assets/BlackPearl.png' = Join-Path $root 'src/BlackPearl.Desktop/Assets/BlackPearl.png'
}
if ($stable) {
    $files['BlackPearl.exe'] = $Exe
    $files['THIRD-PARTY-NOTICES.md'] = Join-Path $root 'packaging/BlackPearl-Windows-NOTICES.md'
    # These components are optional only for local development. Missing one
    # must not silently ship a player without voice, subtitles or track analysis.
    foreach ($name in 'whisper-cli.exe','libcld3.dll','webrtc-apm.dll','silero_vad.onnx','rnnoise.dll','deepfilter.dll') {
        if (!(Test-Path -LiteralPath (Join-Path $MediaDirectory $name) -PathType Leaf)) {
            throw "Missing $name. Run scripts/prepare-gpui-windows.ps1 first."
        }
    }
    $hashes = @{
        'libmpv-2.dll' = '0cdea144d82472c0fa7b74e6184d30cbea123d2bcad9f4f8dec9bded4fccb62a'
        'ffmpeg.exe' = 'ed8f66cb877087a96f5bbb40a2944f0e764f2ad8870d5cb647360d912e62bc07'
        'ffprobe.exe' = 'df0199f606faa88e9ad192732a7c3987acfb647663534c297772e17730611a08'
        'vulkan-1.dll' = '98bc6e33b384f83e8cc36174ce1ba81357611d0cbe03462e1ca58d0663034039'
    }
    foreach ($name in $hashes.Keys) {
        $file = Join-Path $MediaDirectory $name
        if ((Get-FileHash -LiteralPath $file).Hash -ne $hashes[$name]) { throw "Unexpected $name." }
        $files[$name] = $file
    }
    foreach ($name in 'NOTICE-mpv-Copyright.txt','NOTICE-mpv-LICENSE.GPL.txt','NOTICE-mpv-LICENSE.LGPL.txt',
                        'LICENSE-FFmpeg.txt','LICENSE-VulkanRT.txt','LICENSE-soundflow.txt','NOTICE-soundflow.txt') {
        $files["media-licenses/$name"] = Join-Path $MediaDirectory $name
    }
} else {
    $files['blackpearl.exe'] = $Exe
    $files['README.md'] = Join-Path $project 'README.md'
    $loader = Join-Path $MediaDirectory 'vulkan-1.dll'
    if (Test-Path -LiteralPath $loader) { $files['vulkan-1.dll'] = $loader }
}
$model = 'ggml-tiny-q5_1.bin'
$cli = Join-Path $MediaDirectory 'whisper-cli.exe'
if (Test-Path -LiteralPath $cli) {
    $bin = Join-Path $MediaDirectory $model
    if ((Get-FileHash -LiteralPath $bin).Hash -ne '818710568da3ca15689e31a743197b520007872ff9576237bda97bd1b469c3d7') {
        throw 'Use the Whisper Tiny model pinned by BlackPearl.Desktop.'
    }
    $files['whisper-cli.exe'] = $cli
    $files["Models/$model"] = $bin
    $files['media-licenses/LICENSE-whisper.txt'] = Join-Path $root 'src/BlackPearl.Desktop/Models/LICENSE-whisper.txt'
    $files['media-licenses/LICENSE-whisper-cpp.txt'] = Join-Path $MediaDirectory 'LICENSE-whisper-cpp.txt'
}
$nativeHashes = @{
    'libcld3.dll' = '5ac455cf56b3c1a02018e58ff3b49e05371fac622ce4b4fc91177efed717f742'
    'tesseract.exe' = '856d2cddf1b7cd5f014aa92445fc26789116b1b733606d31201f5b32035e36b8'
    'tesseract55.dll' = 'e9903623e901f2d754eb49eea4dbff229f599a8817055a3e3f1c292216670ca9'
    'leptonica-1.85.0.dll' = '64bb1d584bce83db5e5c3625f1857e4bc12993625699cabd0a9b8b76e393bd01'
}
if (Test-Path -LiteralPath (Join-Path $MediaDirectory 'libcld3.dll')) {
    foreach ($name in $nativeHashes.Keys) {
        $file = Join-Path $MediaDirectory $name
        if ((Get-FileHash -LiteralPath $file).Hash -ne $nativeHashes[$name]) {
            throw "Unexpected $name. Use scripts/prepare-gpui-language.py."
        }
        $files[$name] = $file
    }
    foreach ($line in Get-Content -LiteralPath (Join-Path $PSScriptRoot 'gpui-tessdata.sha256')) {
        $digest, $name = $line -split '\s+'
        $file = Join-Path $MediaDirectory "tessdata/$name"
        if ((Get-FileHash -LiteralPath $file).Hash -ne $digest) { throw "Unexpected OCR model $name." }
        $files["Models/tessdata/$name"] = $file
    }
    $files['media-licenses/LICENSE-CLD3.txt'] = Join-Path $MediaDirectory 'LICENSE-CLD3.txt'
    $files['media-licenses/LICENSE-tesseract.txt'] = Join-Path $root 'src/BlackPearl.Desktop/Models/LICENSE-tesseract.txt'
}
if (Test-Path -LiteralPath (Join-Path $MediaDirectory 'webrtc-apm.dll')) {
    $apm = Join-Path $MediaDirectory 'webrtc-apm.dll'
    if ((Get-FileHash -LiteralPath $apm).Hash -ne '89ab213150e0a3f7d0ca6424ef8f72e2402adabcfae8a369976b8b27df207411') {
        throw 'Unexpected WebRTC APM library.'
    }
    $files['webrtc-apm.dll'] = $apm
    $files['media-licenses/LICENSE-webrtc.txt'] = Join-Path $root 'src/BlackPearl.Desktop/Models/LICENSE-webrtc.txt'
}
if (Test-Path -LiteralPath (Join-Path $MediaDirectory 'silero_vad.onnx')) {
    $voiceHashes = @{
        'silero_vad.onnx' = '1a153a22f4509e292a94e67d6f9b85e8deb25b4988682b7e174c65279d8788e3'
        'onnxruntime.dll' = 'cb2fa518b18356617f6f9f460c012501da2819ec7e5c1d80bd8f5de20492db0c'
        'onnxruntime_providers_shared.dll' = '8cea20be64259950cda8643af0ed42c2a424400fc3bb9bb29f9a35cee6b3419f'
    }
    foreach ($name in $voiceHashes.Keys) {
        $file = Join-Path $MediaDirectory $name
        if ((Get-FileHash -LiteralPath $file).Hash -ne $voiceHashes[$name]) { throw "Unexpected $name." }
        $path = if ($name.EndsWith('.onnx')) { "Models/$name" } else { $name }
        $files[$path] = $file
    }
    $files['media-licenses/LICENSE-silero.txt'] = Join-Path $root 'src/BlackPearl.Desktop/Models/LICENSE-silero.txt'
    foreach ($notice in 'LICENSE-onnxruntime.txt','NOTICE-onnxruntime.txt') {
        $files["media-licenses/$notice"] = Join-Path $MediaDirectory $notice
    }
}
foreach ($filter in 'rnnoise','deepfilter') {
    $file = Join-Path $MediaDirectory "$filter.dll"
    if (Test-Path -LiteralPath $file) {
        $files["$filter.dll"] = $file
        $license = if ($filter -eq 'deepfilter') { 'deepfilternet' } else { $filter }
        $files["media-licenses/LICENSE-$license.txt"] = Join-Path $root "src/BlackPearl.Desktop/Models/LICENSE-$license.txt"
    }
}
foreach ($entry in $files.GetEnumerator()) {
    if (!(Test-Path -LiteralPath $entry.Value -PathType Leaf)) { throw "Missing $($entry.Value)" }
    if ($entry.Key -match '\.(exe|dll)$' -and !(Test-WindowsX64 $entry.Value)) {
        throw "$($entry.Key) must be a Windows x64 binary."
    }
}
if (!(Test-EmbeddedShaders $Exe)) {
    throw 'The app has no embedded Direct3D shaders. Rebuild with the Windows SDK or set GPUI_SHADERS_DIR for a cross-build.'
}
if ($stable) {
    $work = "$StageDirectory.$([guid]::NewGuid()).tmp"
    try {
        foreach ($entry in $files.GetEnumerator()) {
            $destination = Join-Path $work $entry.Key
            [void][IO.Directory]::CreateDirectory((Split-Path -Parent $destination))
            [IO.File]::Copy($entry.Value, $destination)
        }
        Publish-TvInstaller $work
        & "$PSScriptRoot/copy-native-runtime.ps1" -Destination $work
        # ONNX Runtime also imports MSVCP140_1, in addition to the base CRT.
        if (!(Test-Path -LiteralPath "$work/msvcp140_1.dll")) { throw 'Missing msvcp140_1.dll.' }
        [IO.Directory]::Move($work, $StageDirectory)
        Write-Host "Staged BlackPearl for Windows x64 in $StageDirectory"
    } finally {
        if (Test-Path -LiteralPath $work) { Remove-Item -LiteralPath $work -Force -Recurse }
    }
    return
}
foreach ($notice in Get-ChildItem -LiteralPath $MediaDirectory -File) {
    if ($notice.Name -match '^(LICENSE|COPYING|NOTICE)([-.][A-Za-z0-9._-]+)?$' -and !$files.Contains($notice.Name)) {
        $files["media-licenses/$($notice.Name)"] = $notice.FullName
    }
}
[void][IO.Directory]::CreateDirectory((Split-Path $Output))
$temp = "$Output.$([guid]::NewGuid()).tmp"
try {
    $archive = [IO.Compression.ZipFile]::Open($temp, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($entry in $files.GetEnumerator()) {
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $entry.Value, $entry.Key, [IO.Compression.CompressionLevel]::Optimal)
        }
    } finally { $archive.Dispose() }
    [IO.File]::Move($temp, $Output, $true)
} finally {
    if (Test-Path -LiteralPath $temp) { Remove-Item -LiteralPath $temp }
}
Get-FileHash -LiteralPath $Output
