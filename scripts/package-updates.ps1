# Writes the file list of the new build (BlackPearl-files-VERSION-win-x64.txt: SHA-256, size and path per line) and
# builds update installers that carry only the files changed since each of the last Previous releases, from their
# published file lists. Releases from before file lists were published are read from their own installer, installed
# silently into a scratch folder on the build machine, which registers it there, so this runs on CI only. The most
# recent release is always installed that way: its update installer is applied over it and must reproduce the new
# build exactly, and the installation must match its published file list.
# Releases from before the app was renamed from Watchroom name their assets Watchroom-*; later ones BlackPearl-*.
param([string]$Version = '', [int]$Previous = 20, [switch]$RustDesktop, [int]$InstallLimit = 3, [string]$Repository = $(if ($env:GITHUB_REPOSITORY) { $env:GITHUB_REPOSITORY } else { 'Svovoniks/BlackPearl' }))
$ErrorActionPreference = 'Stop'

function Get-InstallerCompiler {
    param([string]$Root)
    $sdk = Join-Path $Root '.tools/dotnet/dotnet.exe'
    if (!(Test-Path $sdk)) { $sdk = 'dotnet' }
    $env:DOTNET_CLI_HOME = Join-Path $Root '.tools/cli'
    & $sdk restore (Join-Path $Root 'packaging/Installer.csproj') --configfile (Join-Path $Root 'NuGet.Config') --locked-mode | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'Installer compiler restore failed' }
    $compiler = Get-ChildItem (Join-Path $Root '.nuget/packages/tools.innosetup/7.1.0') -Recurse -Filter ISCC.exe | Select-Object -First 1
    if (!$compiler) { throw 'Inno Setup compiler not found' }
    return $compiler.FullName
}
# Relative path → SHA-256 of every file below Directory, keyed case-insensitively as Windows paths are.
# The uninstaller files Inno Setup adds to an installation are not part of the app.
function Get-FileTable {
    param([string]$Directory)
    $base = [IO.Path]::GetFullPath($Directory).TrimEnd('\') + '\'
    $table = [ordered]@{}
    foreach ($file in Get-ChildItem -LiteralPath $Directory -Recurse -File -Force) {
        $relative = $file.FullName.Substring($base.Length)
        if ($relative -match '^unins\d+\.(exe|dat|msg)$') { continue }
        $table[$relative.ToLowerInvariant()] = [pscustomobject]@{ Path = $relative; Hash = (Get-FileHash -LiteralPath $file.FullName -Algorithm SHA256).Hash; Size = $file.Length }
    }
    return $table
}
# The published file list: one "SHA-256<tab>size<tab>relative path" line per file, read back by the app before it
# uses an update installer.
function Write-FileList {
    param($Table, [string]$Path)
    [IO.File]::WriteAllLines($Path, [string[]]@($Table.Values | ForEach-Object { "$($_.Hash)`t$($_.Size)`t$($_.Path)" }))
}
function Read-FileList {
    param([string]$Path)
    $table = [ordered]@{}
    foreach ($line in [IO.File]::ReadAllLines($Path)) {
        if (!$line) { continue }
        $parts = $line.Split("`t", 3)
        if ($parts.Count -ne 3 -or $parts[0] -notmatch '^[A-Fa-f0-9]{64}$') { throw "Malformed file list $Path" }
        $table[$parts[2].ToLowerInvariant()] = [pscustomobject]@{ Path = $parts[2]; Hash = $parts[0].ToUpperInvariant(); Size = [long]$parts[1] }
    }
    return $table
}
function Assert-SameTable {
    param($Have, $Want, [string]$Name)
    $missing = @($Want.Keys | Where-Object { !$Have.Contains($_) -or $Have[$_].Hash -ne $Want[$_].Hash })
    $extra = @($Have.Keys | Where-Object { !$Want.Contains($_) })
    if ($missing.Count -or $extra.Count) {
        throw "$Name differ. Wrong or missing: $($missing -join ', '). Unexpected: $($extra -join ', ')."
    }
}
# Inno Setup reads braces as constants; a literal one is doubled.
function ConvertTo-InnoPath { param([string]$Path) return $Path.Replace('{', '{{') }
# With -NoWait the compiler keeps running and the result carries its Process; Wait-UpdateInstaller finishes it.
function New-UpdateInstaller {
    param([string]$Compiler, [string]$Script, [string]$From, [string]$To, $Old, [string]$NewFiles, [string]$Stage, [string]$Output, [string[]]$Defines = @(), [switch]$NoWait)
    $new = Get-FileTable $NewFiles
    if (Test-Path -LiteralPath $Stage) { Remove-Item -LiteralPath $Stage -Recurse -Force }
    New-Item -ItemType Directory -Force $Stage | Out-Null
    $changed = @(foreach ($key in $new.Keys) { if (!$Old.Contains($key) -or $Old[$key].Hash -ne $new[$key].Hash) { $new[$key].Path } })
    foreach ($path in $changed) {
        $target = Join-Path $Stage $path
        New-Item -ItemType Directory -Force (Split-Path -Parent $target) | Out-Null
        # The Rust transition replaces most of the WPF payload. Multiple installers
        # can read the same immutable file without copying hundreds of MB per version.
        $source = Join-Path $NewFiles $path
        if ($NoWait) {
            try {
                $null = New-Item -ItemType HardLink -Path $target -Value $source -ErrorAction Stop
                continue
            } catch [System.IO.IOException] {
                # A build directory on another volume cannot share hard links.
            }
        }
        Copy-Item -LiteralPath $source -Destination $target
    }
    $removed = @(foreach ($key in $Old.Keys) { if (!$new.Contains($key)) { $Old[$key].Path } })
    $deletions = Join-Path (Split-Path -Parent $Stage) ((Split-Path -Leaf $Stage) + '-removed.iss')
    $lines = @('[InstallDelete]') + @($removed | ForEach-Object { 'Type: files; Name: "{app}\' + (ConvertTo-InnoPath $_) + '"' })
    [IO.File]::WriteAllLines($deletions, [string[]]$lines)
    $arguments = @('/Qp', "/DAppVersion=$To", "/DUpdateFrom=$From", "/DAppFiles=$Stage", "/DUpdateRemoved=$deletions", "/DOutputFolder=$Output") + $Defines + @($Script)
    $update = [pscustomobject]@{ From = $From; Path = Join-Path $Output "BlackPearl-Update-$From-to-$To-win-x64.exe"; Changed = $changed; Removed = $removed; Process = $null }
    if ($NoWait) {
        $start = [Diagnostics.ProcessStartInfo]::new($Compiler)
        $arguments | ForEach-Object { $start.ArgumentList.Add($_) }
        $start.UseShellExecute = $false
        $update.Process = [Diagnostics.Process]::Start($start)
        return $update
    }
    & $Compiler @arguments
    if ($LASTEXITCODE -ne 0) { throw "Update installer compilation from $From failed" }
    return $update
}
function Wait-UpdateInstaller {
    param($Update)
    $Update.Process.WaitForExit()
    if ($Update.Process.ExitCode -ne 0) { throw "Update installer compilation from $($Update.From) failed" }
    $Update.Process.Dispose(); $Update.Process = $null
    Write-Host "Update from $($Update.From): $($Update.Changed.Count) changed files, $($Update.Removed.Count) removed, $([Math]::Round((Get-Item $Update.Path).Length / 1MB, 1)) MB"
}
# Antivirus products may deny or lock a program started the moment it is written, so those two errors are retried
# for a minute.
function Start-Program {
    param([string]$Path, [string[]]$Arguments)
    $start = [Diagnostics.ProcessStartInfo]::new($Path, ($Arguments -join ' '))
    $deadline = [datetime]::UtcNow.AddMinutes(1)
    while ($true) {
        try { return [Diagnostics.Process]::Start($start) }
        catch {
            $failure = $_.Exception; while ($failure -and $failure -isnot [ComponentModel.Win32Exception]) { $failure = $failure.InnerException }
            if (!$failure -or $failure.NativeErrorCode -notin 5, 32 -or [datetime]::UtcNow -ge $deadline) { throw }
        }
        Start-Sleep -Seconds 2
    }
}
# Antivirus products may even quarantine an installer started the moment it is written, so a fresh one gets a few
# seconds for their scan.
function Wait-AntivirusScan {
    param([string]$Path)
    $age = [datetime]::UtcNow - (Get-Item -LiteralPath $Path).LastWriteTimeUtc
    if ($age -lt [TimeSpan]::FromSeconds(5)) { Start-Sleep -Milliseconds ([int](5000 - $age.TotalMilliseconds)) }
}
function Invoke-Installer {
    param([string]$Path, [string[]]$Arguments)
    # Waited on directly: some sandboxes refuse Start-Process -Wait, which needs a job object.
    Wait-AntivirusScan $Path
    $process = Start-Program $Path $Arguments
    if (!$process.WaitForExit(600000)) { $process.Kill($true); throw "$(Split-Path -Leaf $Path) did not finish in 10 minutes" }
    return $process.ExitCode
}
function Install-Silently {
    param([string]$Installer, [string]$Directory, [string]$Log)
    # /DIR is quoted for Inno Setup's command line parser; scratch folders have no quotes in them.
    $code = Invoke-Installer $Installer @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', '/CURRENTUSER', "/LOG=`"$Log`"", "/DIR=`"$Directory`"")
    if ($code -ne 0) { throw "$(Split-Path -Leaf $Installer) exited with $code; see $Log" }
}
function Uninstall-Silently {
    param([string]$Directory)
    $uninstaller = Join-Path $Directory 'unins000.exe'
    if (!(Test-Path -LiteralPath $uninstaller)) { return }
    $null = Invoke-Installer $uninstaller @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART')
    # The uninstaller hands over to a copy of itself in the temp folder and returns; the copy removes the original last.
    $deadline = [datetime]::UtcNow.AddMinutes(5)
    while ((Test-Path -LiteralPath $uninstaller) -and [datetime]::UtcNow -lt $deadline) { Start-Sleep -Milliseconds 250 }
    if (Test-Path -LiteralPath $uninstaller) { throw "Uninstalling $Directory did not finish" }
}
# The installation must hold exactly the new build: every file with its hash and nothing the new version dropped.
function Assert-SameFiles {
    param([string]$Installed, [string]$Expected, [string]$Name)
    Assert-SameTable (Get-FileTable $Installed) (Get-FileTable $Expected) "$Name and the new build"
}
# The asset of an earlier release named BlackPearl-<Kind>-VERSION-win-x64.<extension>, or Watchroom-... before the rename.
function Get-ReleaseAssetName {
    param($Release, [string]$Kind, [string]$From, [string]$Extension)
    foreach ($app in 'BlackPearl', 'Watchroom') {
        $name = "$app-$Kind-$From-win-x64.$Extension"
        if (@($Release.assets | Where-Object name -CEQ $name).Count -eq 1) { return $name }
    }
    return "BlackPearl-$Kind-$From-win-x64.$Extension"
}
function Get-VerifiedAsset {
    param($Release, [string]$Name, [string]$Destination)
    $asset = @($Release.assets | Where-Object name -CEQ $Name)
    if ($asset.Count -ne 1 -or $asset[0].digest -cnotmatch '^sha256:[a-f0-9]{64}$') { return $null }
    # GitHub sometimes answers a download with a 502 or 504; one lost the 0.3.111 release build.
    Invoke-WebRequest -Uri $asset[0].browser_download_url -OutFile $Destination -TimeoutSec 600 -MaximumRetryCount 4 -RetryIntervalSec 5
    if ('sha256:' + (Get-FileHash $Destination -Algorithm SHA256).Hash.ToLowerInvariant() -cne $asset[0].digest) { throw "$Name does not match its published digest" }
    return $Destination
}

# Dot-sourcing exposes the helpers to scripts/update-package-checks.ps1 without building anything.
if ($MyInvocation.InvocationName -eq '.') { return }
if ($env:GITHUB_ACTIONS -ne 'true') { throw 'package-updates.ps1 installs earlier releases into the current user profile, so it runs on CI only.' }
$root = Split-Path -Parent $PSScriptRoot
if (!$Version) { $Version = ([xml](Get-Content (Join-Path $root 'Directory.Build.props') -Raw)).Project.PropertyGroup.Version }
$current = [Version]$Version
$app = Join-Path $root 'artifacts/BlackPearl'
if (!(Test-Path (Join-Path $app 'BlackPearl.exe'))) { throw 'Package the app with scripts/package.ps1 first' }
$output = Join-Path $root 'artifacts'
Write-FileList (Get-FileTable $app) (Join-Path $output "BlackPearl-files-$Version-win-x64.txt")
$compiler = Get-InstallerCompiler $root
$script = Join-Path $root 'packaging/BlackPearl.iss'
$headers = @{ Accept = 'application/vnd.github+json'; 'User-Agent' = 'BlackPearl-build' }
if ($env:GH_TOKEN) { $headers.Authorization = "Bearer $env:GH_TOKEN" }
$releases = Invoke-RestMethod "https://api.github.com/repos/$Repository/releases?per_page=100" -Headers $headers -MaximumRetryCount 4 -RetryIntervalSec 5
$earlier = @($releases | Where-Object { !$_.draft -and !$_.prerelease -and $_.tag_name -match '^v(\d+\.\d+\.\d+)$' -and [Version]$Matches[1] -lt $current } |
    Sort-Object { [Version]$_.tag_name.Substring(1) } -Descending | Select-Object -First $Previous)
$scratch = Join-Path $output ('update-build-' + [Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force $scratch | Out-Null
# Updates built from a published file list compile in the background, a few at a time, while earlier releases are
# installed and checked; each compiler uses about two cores.
$waiting = [Collections.Generic.Queue[object]]::new()
$building = [Collections.Generic.List[object]]::new()
$limit = [Math]::Max(2, [int]([Environment]::ProcessorCount / 2))
function Step-UpdateBuilds {
    param([switch]$Finish)
    while ($true) {
        foreach ($update in @($building | Where-Object { $_.Process.HasExited })) {
            Wait-UpdateInstaller $update
            $null = $building.Remove($update)
            Remove-Item -LiteralPath (Join-Path $output "BlackPearl-Update-$($update.From)") -Recurse -Force
        }
        while ($building.Count -lt $limit -and $waiting.Count) {
            $next = $waiting.Dequeue()
            $building.Add((New-UpdateInstaller $compiler $script $next.From $Version $next.Old $app (Join-Path $output "BlackPearl-Update-$($next.From)") $output -NoWait))
        }
        if (!$Finish -or !$building.Count) { return }
        $building[0].Process.WaitForExit()
    }
}
$installs = 0
$toInstall = [Collections.Generic.List[object]]::new()
try {
    foreach ($release in $earlier) {
        $from = $release.tag_name.Substring(1)
        $list = Get-VerifiedAsset $release (Get-ReleaseAssetName $release 'files' $from 'txt') (Join-Path $scratch "files-$from.txt")
        $setup = Get-ReleaseAssetName $release 'Setup' $from 'exe'
        $newest = $release -eq $earlier[0]
        $old = if ($list) { Read-FileList $list }
        $installable = $installs -lt $InstallLimit -and @($release.assets | Where-Object name -CEQ $setup).Count -eq 1
        if ($old -and (!$newest -or !$installable)) {
            $waiting.Enqueue([pscustomobject]@{ From = $from; Old = $old })
            Step-UpdateBuilds
            continue
        }
        if (!$installable) { Write-Host "Skipping $from`: no published file list"; continue }
        $installer = Get-VerifiedAsset $release $setup (Join-Path $scratch $setup)
        if (!$installer) { Write-Host "Skipping $from`: no verifiable installer"; continue }
        $installs++
        $toInstall.Add([pscustomobject]@{ From = $from; Old = $old; Installer = $installer })
        Step-UpdateBuilds
    }
    if ($RustDesktop) {
        . (Join-Path $PSScriptRoot 'check-stable-install.ps1')
        if (!$earlier.Count -or !$toInstall.Count -or $toInstall[0].From -cne $earlier[0].tag_name.Substring(1)) {
            throw 'The latest stable Windows installer must pass the direct upgrade test.'
        }
    }
    foreach ($entry in $toInstall) {
        $from = $entry.From
        $installed = Join-Path $scratch "installed-$from"
        Install-Silently $entry.Installer $installed (Join-Path $scratch "install-$from.log")
        try {
            Step-UpdateBuilds
            $table = Get-FileTable $installed
            if ($entry.Old) { Assert-SameTable $table $entry.Old "The installed $from and its published file list" }
            $update = New-UpdateInstaller $compiler $script $from $Version $table $app (Join-Path $output 'BlackPearl-Update') $output
            Write-Host "Update from $from`: $($update.Changed.Count) changed files, $($update.Removed.Count) removed, $([Math]::Round((Get-Item $update.Path).Length / 1MB, 1)) MB, applied"
            Step-UpdateBuilds
            $code = Invoke-Installer $update.Path @('/VERYSILENT', '/SUPPRESSMSGBOXES', '/NORESTART', "/LOG=`"$(Join-Path $scratch "update-$from.log")`"", "/DIR=`"$installed`"")
            if ($code -ne 0) { throw "Update installer from $from exited with $code" }
            Assert-SameFiles $installed $app "The update from $from"
            if ($RustDesktop) { Assert-StableInstall $installed $Version }
        }
        finally { Uninstall-Silently $installed }
        Step-UpdateBuilds
    }
    Step-UpdateBuilds -Finish
}
finally {
    foreach ($update in $building) { if (!$update.Process.HasExited) { $update.Process.Kill() }; $update.Process.WaitForExit() }
    Remove-Item -LiteralPath $scratch -Recurse -Force -ErrorAction SilentlyContinue
    Get-ChildItem -LiteralPath $output -Directory -Filter 'BlackPearl-Update*' | Remove-Item -Recurse -Force
    Get-ChildItem -LiteralPath $output -File -Filter 'BlackPearl-Update*-removed.iss' | Remove-Item -Force
}
