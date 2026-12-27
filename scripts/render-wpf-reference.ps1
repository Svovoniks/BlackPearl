#Requires -Version 7.0
# Capture the WPF reference in the migration worktree. Keep renders private.
# -Plan lists the exact jobs without copying, compiling or running anything.
[CmdletBinding()]
param([switch]$Plan, [switch]$SettingsOnly)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$jobs = foreach ($size in @(@(1280,850), @(980,600))) {
    foreach ($scale in '1','1.25','1.5','1.75') {
        [pscustomobject]@{ Width=$size[0]; Height=$size[1]; Scale=$scale; Name="$($size[0])x$($size[1])-$scale" }
    }
}
if ($Plan) { $jobs; return }
if (!$IsWindows) { throw 'WPF reference capture requires a Windows desktop.' }
if (!(Test-Path -LiteralPath (Join-Path $root '.git') -PathType Leaf)) {
    throw 'Run this helper from a linked git worktree to protect the main checkout.'
}
$run = [guid]::NewGuid().ToString('N')
$output = Join-Path $root "artifacts/wpf-reference-$run"
$scratch = Join-Path $env:LOCALAPPDATA "BlackPearl-scratch/reference-$run"
$project = Join-Path $root 'tests/BlackPearl.DesktopChecks'
[void][IO.Directory]::CreateDirectory($output)
# The standard copy tool builds DesktopChecks in Release configuration first.
& (Join-Path $PSScriptRoot 'scratch-library.ps1') -Destination $scratch
if (!(Test-Path -LiteralPath (Join-Path $scratch 'library.db') -PathType Leaf)) {
    throw 'No scratch database was created. WPF was not launched.'
}
$exe = Join-Path $project 'bin/Release/net10.0-windows10.0.17763.0/BlackPearl.DesktopChecks.exe'
if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw "Missing desktop checks executable at $exe" }
$commit = git -C $root rev-parse HEAD
if ($LASTEXITCODE) { throw 'Could not identify the WPF version.' }
Set-Content -LiteralPath (Join-Path $output 'commit.txt') -Value $commit
foreach ($job in $jobs) {
    $dir = Join-Path $output $job.Name
    [void][IO.Directory]::CreateDirectory($dir)
    $info = [Diagnostics.ProcessStartInfo]::new($exe)
    $info.UseShellExecute = $false
    $info.WorkingDirectory = $root
    $info.Environment['BLACKPEARL_DATA'] = $scratch
    $info.Environment['BLACKPEARL_DISABLE_UPDATES'] = '1'
    $info.Environment['BLACKPEARL_FOLLOW_SYSTEM'] = 'off'
    $info.Environment['BLACKPEARL_PHONE_HOST'] = 'off'
    $info.Environment['BLACKPEARL_PHONE_LAN'] = 'loopback'
    $info.RedirectStandardOutput = $true
    $info.RedirectStandardError = $true
    foreach ($value in @('--render-screens',$dir,$job.Width,$job.Height,'--scale',$job.Scale)) {
        $info.ArgumentList.Add([string]$value)
    }
    if ($SettingsOnly) { $info.ArgumentList.Add('--settings') }
    $process = [Diagnostics.Process]::Start($info)
    try {
        $out = $process.StandardOutput.ReadToEndAsync()
        $errors = $process.StandardError.ReadToEndAsync()
        $finished = $process.WaitForExit(600000)
        if (!$finished) { $process.Kill($true); $process.WaitForExit() }
        $log = $out.Result + $errors.Result
        Set-Content -LiteralPath (Join-Path $dir 'render.log') -Value $log
        $log -split '\r?\n' | Where-Object { $_ -match '^(CLIPPED|DEAD EDGE|Rendering at)' } | Write-Host
        $count = @(Get-ChildItem -LiteralPath $dir -Filter '*.png' -File).Count
        Write-Host "$($job.Name) produced $count reference images."
        if (!$finished -or $process.ExitCode -ne 0 -or !$count) { throw "Incomplete reference capture. Inspect $dir/render.log." }
    } finally { $process.Dispose() }
}
Write-Host "Private reference images and logs in $output"
Write-Host "Scratch copy used by WPF in $scratch"
