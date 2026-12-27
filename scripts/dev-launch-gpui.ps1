# Invoked by ./scripts/dev-launch.ps1 -Gpui. The WPF launcher requires a .NET
# apphost and DLL, while Cargo emits a single executable on both platforms.
param(
    [Parameter(Mandatory)][string]$Root,
    [string]$Exe, [string]$Data, [switch]$Scratch, [string[]]$Arguments,
    [switch]$PhoneLan, [switch]$Stop, [int]$WaitSeconds
)
$ErrorActionPreference = 'Stop'
$project = Join-Path $Root 'src/BlackPearl.Gpui'
$program = if ($IsWindows) { 'blackpearl.exe' } else { 'blackpearl' }
$explicit = [bool]$Exe
if (!$Exe) { $Exe = Join-Path $project "target/debug/$program" }
if ($explicit) { $Exe = (Resolve-Path -LiteralPath $Exe).Path }
if (!$explicit -and !(Test-Path -LiteralPath $Exe) -and $Stop) { return }
$folder = Split-Path $Exe
if ((Split-Path $Exe -Leaf) -ne $program -or
    ($IsWindows -and $Exe.StartsWith((Join-Path $env:LOCALAPPDATA 'Programs\'), [StringComparison]::OrdinalIgnoreCase)) -or
    (Test-Path (Join-Path $folder 'BlackPearl.dll'))) {
    throw 'Choose the BlackPearl executable built by Cargo.'
}
if ($Scratch -and $Data) { throw 'Use either -Scratch or -Data.' }
if ($Arguments -contains '--data-dir') { throw 'Choose the data directory with -Data.' }
$built = if (Test-Path -LiteralPath $Exe) { (Get-Item -LiteralPath $Exe).LastWriteTime } else { [datetime]::MinValue }
if (!$Stop) {
    $source = @(Get-ChildItem (Join-Path $project 'src') -Recurse -File) +
        @('Cargo.toml','Cargo.lock','build.rs','app.rc' | ForEach-Object { Get-Item -LiteralPath (Join-Path $project $_) }) +
        @(Get-Item (Join-Path $Root 'Directory.Build.props'),
            (Join-Path $Root 'src/BlackPearl.Core/FilenameModel.Weights.cs'),
            (Join-Path $Root 'src/BlackPearl.Desktop/Assets/BlackPearl.png'),
            (Join-Path $Root 'src/BlackPearl.Desktop/Assets/BlackPearl.ico'),
            (Join-Path $Root 'src/BlackPearl.Desktop/Assets/Tmdb.png'))
    $stale = $source | Where-Object LastWriteTime -GT $built | Select-Object -First 1
    if ($stale) {
        if ($explicit) { throw "$Exe is older than $($stale.Name). Rebuild the selected executable." }
        # Cargo knows which files are test-only and whether any source in the
        # executable really changed. Never start the old binary on build failure.
        $envTarget = $env:CARGO_TARGET_DIR
        try {
            $env:CARGO_TARGET_DIR = Join-Path $project 'target'
            cargo build --locked --manifest-path (Join-Path $project 'Cargo.toml')
            if ($LASTEXITCODE) { throw 'Rebuilding the preview failed.' }
            $built = (Get-Item -LiteralPath $Exe).LastWriteTime
        } finally { $env:CARGO_TARGET_DIR = $envTarget }
    }
}
# Only the preview launched with this exact executable responds to this file.
foreach ($old in Get-Process -Name blackpearl -ErrorAction SilentlyContinue) {
    # Cargo replaces the binary on rebuild. Linux appends " (deleted)" to
    # the old /proc/<pid>/exe path, even though its window is still running.
    $same = if ($IsLinux) { $old.Path -ceq $Exe -or $old.Path -ceq "$Exe (deleted)" } else { $old.Path -eq $Exe }
    if (!$same -or !(Test-Path -LiteralPath (Join-Path $folder ".blackpearl-$($old.Id).ready"))) { continue }
    Set-Content -LiteralPath (Join-Path $folder ".blackpearl-$($old.Id).stop") -Value 'stop'
    if (!$old.WaitForExit(20000)) { throw "Preview $($old.Id) did not close. The library may still be open." }
}
if ($Stop) { return }
if ($Scratch) {
    $Data = Join-Path ([IO.Path]::GetTempPath()) "BlackPearl-GPUI-$([guid]::NewGuid())"
    if ($IsWindows) { & (Join-Path $PSScriptRoot 'scratch-library.ps1') -Destination $Data }
}
if (!$Data) { $Data = Join-Path $Root '.tools/gpui-dev-data' }
$Data = [IO.Path]::GetFullPath($Data)
if ($IsWindows) {
    foreach ($name in 'BlackPearl', 'Watchroom') {
        if ($Data.TrimEnd('\') -eq (Join-Path $env:LOCALAPPDATA $name)) { throw 'Use -Scratch for a copy of the Windows library.' }
    }
}
$start = [Diagnostics.ProcessStartInfo]::new($Exe)
$start.UseShellExecute = $false
$start.WorkingDirectory = $folder
$start.Environment['BLACKPEARL_DEV_LAUNCH'] = '1'
$start.Environment['BLACKPEARL_GPUI_DATA'] = $Data
# Plugin installs, updates and removal belong to the scratch copy too.
foreach ($key in 'BLACKPEARL_PLUGINS', 'WATCHROOM_PLUGINS') {
    [void]$start.Environment.Remove($key)
}
$start.Environment['BLACKPEARL_DISABLE_UPDATES'] = '1'
$start.Environment['BLACKPEARL_FOLLOW_SYSTEM'] = 'off'
$start.Environment['BLACKPEARL_PHONE_LAN'] = if ($PhoneLan) { 'on' } else { 'loopback' }
foreach ($arg in $Arguments) { $start.ArgumentList.Add($arg) }
$process = [Diagnostics.Process]::Start($start)
$ready = Join-Path $folder ".blackpearl-$($process.Id).ready"
$deadline = (Get-Date).AddSeconds($WaitSeconds)
while (!(Test-Path $ready) -and !$process.HasExited -and (Get-Date) -lt $deadline) { Start-Sleep -Milliseconds 150 }
if ($process.HasExited) {
    $failure = Join-Path $folder ".blackpearl-$($process.Id).failed"
    $reason = if (Test-Path -LiteralPath $failure -PathType Leaf) {
        $message = Get-Content -LiteralPath $failure -Raw
        Remove-Item -LiteralPath $failure -Force
        " $message"
    }
    throw "Preview exited before the window was ready, code $($process.ExitCode).$reason"
}
if (!(Test-Path $ready)) { throw "No frame from process $($process.Id) after $WaitSeconds seconds." }
$commit = git -C $Root rev-parse --short HEAD
$dirty = if (git -C $Root status --porcelain) { ' plus uncommitted changes' } else { '' }
Write-Host "Running GPUI development build $($process.Id) at $Exe"
Write-Host "  built $built from $commit$dirty"
Write-Host "  library $Data"
