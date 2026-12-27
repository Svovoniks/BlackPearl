# Exercise the exact staged files, including the result of updating a prior installation.
# This command returns before opening any user profile or initializing a window.
function Assert-StableInstall {
    param([string]$Directory, [string]$Version)
    foreach ($name in 'BlackPearl.exe', 'libmpv-2.dll', 'ffmpeg.exe', 'ffprobe.exe', 'whisper-cli.exe',
                      'BlackPearl.TvInstall.exe', 'media-licenses/dotnet/LICENSE.TXT', 'media-licenses/dotnet/THIRD-PARTY-NOTICES.TXT',
                      'Models/ggml-tiny-q5_1.bin', 'Models/silero_vad.onnx', 'onnxruntime.dll',
                      'webrtc-apm.dll', 'deepfilter.dll', 'rnnoise.dll', 'vulkan-1.dll', 'libcld3.dll',
                      'Assets/BlackPearl.png', 'Assets/NewEpisodes.ico', 'tesseract.exe', 'msvcp140_1.dll') {
        if (!(Test-Path -LiteralPath (Join-Path $Directory $name) -PathType Leaf)) { throw "Missing $name in stable installer." }
    }
    $exe = Join-Path $Directory 'BlackPearl.exe'
    if ([Diagnostics.FileVersionInfo]::GetVersionInfo($exe).ProductVersion -cne $Version) { throw 'Installed Rust version differs from the update.' }
    $probes = [ordered]@{
        'BlackPearl.exe' = '--check-install'
        'BlackPearl.TvInstall.exe' = '--check-install'
        'whisper-cli.exe' = '--help'
        'tesseract.exe' = '--version'
    }
    foreach ($entry in $probes.GetEnumerator()) {
        $start = [Diagnostics.ProcessStartInfo]::new((Join-Path $Directory $entry.Key), $entry.Value)
        $start.UseShellExecute = $false
        $start.WorkingDirectory = $Directory
        $start.Environment.Remove('BLACKPEARL_FFMPEG') | Out-Null
        $start.Environment['PATH'] = "$env:SystemRoot\System32;$env:SystemRoot"
        $process = [Diagnostics.Process]::Start($start)
        try {
            if (!$process.WaitForExit(60000)) { $process.Kill($true); throw "Installed $($entry.Key) check timed out." }
            if ($process.ExitCode -ne 0) { throw "Installed $($entry.Key) check failed ($($process.ExitCode))." }
        } finally { $process.Dispose() }
    }
    Write-Host "Verified BlackPearl $Version, libmpv, FFmpeg and ffprobe."
}
