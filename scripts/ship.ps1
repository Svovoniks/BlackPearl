#Requires -Version 7.0
# Ships an app update through a reviewed pull request; see UPDATES.md.
#   ship.ps1 -Message ... -BodyFile ...   push the branch, open or update its pull request, and start the release checks
#   ship.ps1 -Status                      show the pull request's release checks, CI and review verdict
#   ship.ps1 -Merge                       merge the approved, checked pull request, tag it, and verify the release
#                                         (waits at most -WaitMinutes per run, then exits 3 and names the command that continues)
#   ship.ps1 -NoRelease [-Merge]          the same for a change the user does not want released: no version bump, tag, or release
#   ship.ps1 -VerifyOnly -Version x.y.z   finish verifying an already pushed tag
#   ship.ps1 -CheckCommit <sha>           run the release checks on a commit and record the result (started by ship.ps1)
[CmdletBinding()]
param(
    [string]$Message = '',
    [string]$BodyFile = '',
    [string]$Title = '',
    [string]$Version = '',
    [string]$Sdk = '',
    [int]$Pr = 0,
    [switch]$Plan,
    [switch]$Merge,
    [switch]$Status,
    [switch]$NoRelease,
    [switch]$VerifyOnly,
    [string]$CheckCommit = '',
    [string]$Branch = '',
    [string]$CheckLog = '',
    [ValidateRange(1, 120)][int]$TimeoutMinutes = 60,
    # How long -Merge and -VerifyOnly wait in one run before they stop and name the command that continues; 0 waits up
    # to -TimeoutMinutes. Agents run these in the foreground for this reason; see "Waiting in the foreground" in UPDATES.md.
    [ValidateRange(0, 120)][int]$WaitMinutes = 6,
    # The deadline of a ship that an earlier run started, as a UTC round-trip time. The command a stopped run names
    # carries it, so -TimeoutMinutes counts from the first run instead of starting again with every rerun.
    [string]$Until = ''
)
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'github-pr.ps1')

# Raised when -WaitMinutes runs out while the release is still on its way. It is not a failure: the message names the
# command that carries on, and the script exits with code 3.
class ShipPausedException : System.Exception {
    ShipPausedException([string]$Message) : base($Message) {}
}
function Get-ShipPauseAt {
    param([int]$Minutes, [datetime]$Now = [datetime]::UtcNow)
    if ($Minutes -le 0) { return [datetime]::MaxValue }
    return $Now.AddMinutes($Minutes)
}
function Suspend-ShipWhenDue {
    param([datetime]$PauseAt, [string]$Waiting, [string]$Resume)
    if ([datetime]::UtcNow -lt $PauseAt) { return }
    throw [ShipPausedException]::new("Not finished: $Waiting. Run $Resume in the foreground now to keep waiting. Do not end your turn or report the ship as done until a run exits with code 0, or report the failure if one fails.")
}
function Get-ShipDeadline {
    param([string]$Until, [int]$TimeoutMinutes, [datetime]$Now = [datetime]::UtcNow)
    if (!$Until) { return $Now.AddMinutes($TimeoutMinutes) }
    $parsed = [datetime]::MinValue
    if (![datetime]::TryParse($Until, [Globalization.CultureInfo]::InvariantCulture, [Globalization.DateTimeStyles]::RoundtripKind, [ref]$parsed) -or $parsed.Kind -ne [DateTimeKind]::Utc) {
        throw "-Until takes the UTC time a stopped run printed, such as 2026-01-01T00:00:00.0000000Z, not '$Until'."
    }
    return $parsed
}
function Format-ShipResume {
    param([string]$Command, [datetime]$Deadline, [int]$WaitMinutes)
    return "$Command -Until '$($Deadline.ToUniversalTime().ToString('o'))' -WaitMinutes $WaitMinutes"
}
function Get-ShipVersion {
    param([string]$Requested, [string]$Latest, [string]$Source)
    foreach ($value in @($Latest, $Source)) {
        if ($value -notmatch '^\d+\.\d+\.\d+$') { throw "Invalid version: $value" }
    }
    $floor = if ([version]$Latest -gt [version]$Source) { [version]$Latest } else { [version]$Source }
    if (!$Requested) { $Requested = "$($floor.Major).$($floor.Minor).$($floor.Build + 1)" }
    if ($Requested -notmatch '^\d+\.\d+\.\d+$' -or [version]$Requested -le $floor) {
        throw "Version '$Requested' must have three numeric components and be higher than $floor."
    }
    return $Requested
}
function Get-PullRequestVersion {
    param([string]$Requested, [string]$Latest, [string]$MasterVersion, [string]$BranchVersion)
    # A branch already above every release keeps its version across review rounds.
    if (!$Requested -and $BranchVersion -match '^\d+\.\d+\.\d+$' -and
        [version]$BranchVersion -gt [version]$Latest -and [version]$BranchVersion -gt [version]$MasterVersion) {
        return $BranchVersion
    }
    return Get-ShipVersion $Requested $Latest $MasterVersion
}
function Get-PropsVersion {
    param([string]$Root, [string]$Revision)
    $props = (Invoke-Native git @('-C', $Root, 'show', "${Revision}:Directory.Build.props")) -join "`n"
    return ([xml]$props).Project.PropertyGroup.Version
}
function Assert-ShipPathName {
    param([string]$Path)
    $relative = $Path.Replace('\', '/')
    # The app icon, approved attribution logo and postplay promo belong to the app, unlike local
    # reports and generated media. Keep the exception to these exact source paths.
    $attributionLogo = $relative -ceq 'src/BlackPearl.Desktop/Assets/BlackPearl.png' -or $relative -ceq 'src/BlackPearl.Desktop/Assets/Tmdb.png' -or $relative -ceq 'src/BlackPearl.Desktop/Assets/Promo/teaser-clam-intro.mp4'
    if ($relative -match '^\.\.(?:/|$)' -or [IO.Path]::IsPathRooted($relative) -or
        $relative -match '(^|/)(sites|artifacts|\.tools|\.nuget|bin|obj|node_modules|data|logs|credentials)(/|$)' -or
        ($relative -match '(?i)(^|/)(\.env[^/]*|.*\.(html?|png|jpe?g|mp4|mkv|sqlite|db|pfx|pem|key|env))$' -and !$attributionLogo) -or
        $relative -notmatch '^(src/|tests/|scripts/|packaging/|deploy/|\.gitattributes$|\.nomedia$|\.github/workflows/|\.claude/skills/|[^/]+\.(md|props|targets|slnx|ps1)|NuGet\.Config$|global\.json$)') {
        throw "Not a release source path: $Path"
    }
    return $relative
}
function Save-BuildCache {
    param([string]$Checkout)
    foreach ($entry in Get-BuildCacheEntries $Checkout) {
        if ((Test-Path -LiteralPath $entry.Cache) -or !(Test-Path -LiteralPath $entry.Path)) { continue }
        $partial = "$($entry.Cache).partial-$([guid]::NewGuid().ToString('N'))"
        New-Item -ItemType Directory -Force -Path $partial | Out-Null
        Copy-Item -Path (Join-Path $entry.Path $entry.Files) -Destination $partial -Recurse
        try { Move-Item -LiteralPath $partial -Destination $entry.Cache }
        catch { Remove-Item -LiteralPath $partial -Recurse -Force; continue } # another run saved it first
        # Only the newest inputs are kept.
        Get-ChildItem -LiteralPath (Split-Path -Parent $entry.Cache) -Directory -Filter "$($entry.Kind)-*" |
            Where-Object { $_.FullName -ne $entry.Cache -and $_.Name -notlike '*.partial-*' } | Remove-Item -Recurse -Force
    }
}
function Invoke-ReleaseChecks {
    param([string]$Checkout, [string]$Sdk, [string]$PackagePath)
    Push-Location $Checkout
    try {
        Restore-BuildCache $Checkout
        Invoke-Native $Sdk @('restore', 'BlackPearl.slnx', '--locked-mode', "-p:RestorePackagesPath=$PackagePath")
        Invoke-Native $Sdk @('build', 'BlackPearl.slnx', '-c', 'Release', '--no-restore', "-p:RestorePackagesPath=$PackagePath")
        Save-BuildCache $Checkout
        # The same list of checks the workflow runs, from the checked commit itself.
        $shell = (Get-Process -Id $PID).Path
        $failure = Join-Path ([IO.Path]::GetTempPath()) ('blackpearl-check-failure-' + [guid]::NewGuid().ToString('N') + '.txt')
        try { Invoke-Native $shell @('-NoProfile', '-File', (Join-Path $Checkout 'scripts/release-checks.ps1'), '-Lane', 'all', '-Sdk', $Sdk, '-FailureFile', $failure) }
        catch {
            # Name the failing check rather than the script that ran it.
            if (Test-Path -LiteralPath $failure) { throw (Get-Content -LiteralPath $failure -Raw).Trim() }
            throw
        }
        Invoke-Native git @('diff', '--exit-code')
    }
    finally {
        if ($failure) { Remove-Item -LiteralPath $failure -ErrorAction SilentlyContinue }
        Pop-Location
    }
}
function Resolve-ShipSdk {
    param([string]$Root, [string]$Requested)
    $sdk = $Requested
    if (!$sdk) {
        $mainCheckout = Split-Path -Parent (Invoke-Native git @('-C', $Root, 'rev-parse', '--path-format=absolute', '--git-common-dir')).Trim()
        $sdk = @((Join-Path $Root '.tools/dotnet/dotnet.exe'), (Join-Path $mainCheckout '.tools/dotnet/dotnet.exe')) |
            Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
        if (!$sdk) { $sdk = (Get-Command dotnet -ErrorAction Stop).Source }
    }
    return (Resolve-Path -LiteralPath $sdk).Path
}
# Removes a copy of a commit made for release checks. Git deletes what it can and forgets the worktree even when a file
# is still in use; the rest goes once nothing holds it. Returns whether the copy is gone.
function Remove-CheckCopy {
    param([string]$Root, [string]$Path)
    if (Test-Path -LiteralPath $Path) { & git -C $Root worktree remove --force $Path 2>$null }
    $full = [IO.Path]::GetFullPath($Path)
    # Only a folder this script made: blackpearl-ship-<guid> directly under the temp directory.
    if ((Test-Path -LiteralPath $full) -and (Split-Path -Leaf $full) -match '^blackpearl-ship-[a-f0-9]{32}$' -and
        [IO.Path]::GetFullPath((Split-Path -Parent $full)).TrimEnd('\', '/') -ieq [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\', '/')) {
        Remove-Item -LiteralPath $full -Recurse -Force -ErrorAction SilentlyContinue
    }
    & git -C $Root worktree prune 2>$null
    return !(Test-Path -LiteralPath $Path)
}
# A run that was interrupted or failed keeps its copy of the commit for investigation until the commit is checked again
# or a newer commit of the branch replaces it. The record names the copy until it is gone.
function Remove-StaleCheckCopy {
    param([string]$Root, [string]$RecordPath)
    $state = Get-CheckState $RecordPath
    if ($state.State -in 'missing', 'running' -or !$state.PSObject.Properties['Checkout'] -or !$state.Checkout) { return }
    if (!(Remove-CheckCopy $Root $state.Checkout)) { return }
    $record = @{}; $state.PSObject.Properties | ForEach-Object { $record[$_.Name] = $_.Value }
    $record.Remove('Checkout')
    Write-CheckRecord $RecordPath $record
}
# Runs the release checks on a clean copy of the commit and records running, then passed or failed, for -Merge and
# reviewers. It runs in its own process (ship.ps1 -CheckCommit), whose id the record keeps: in the background after a
# push, or in the foreground when -Merge finds the background run interrupted.
function Invoke-CheckRun {
    param([string]$Root, [string]$Commit, [string]$Sdk, [string]$Branch = '', [string]$Log = '')
    $recordPath = Get-CheckRecordPath $Root $Commit
    Remove-StaleCheckCopy $Root $recordPath
    # A clean copy: untracked files in the worktree cannot affect the result, and SQLite fixture paths stay within
    # legacy Windows limits under the temp directory.
    $checkout = Join-Path ([IO.Path]::GetTempPath()) ('blackpearl-ship-' + [guid]::NewGuid().ToString('N'))
    $record = @{
        Commit = $Commit; Branch = $Branch; State = 'running'; Started = [datetime]::UtcNow.ToString('o'); Log = $Log; Checkout = $checkout
        Pid = $PID; ProcessStart = (Get-Process -Id $PID).StartTime.ToUniversalTime().Ticks
    }
    Write-CheckRecord $recordPath $record
    $originalPath = $env:PATH
    $turn = $null
    try {
        $turn = Enter-ReleaseCheckTurn "BlackPearl $($Commit.Substring(0, 8))$(if ($Branch) { " ($Branch)" })" {
            param($holder)
            Write-Host "Waiting for the release checks of $holder to finish: release checks on this computer take turns."
            $record.WaitingFor = $holder
            Write-CheckRecord $recordPath $record
        }
        if ($record.ContainsKey('WaitingFor')) {
            $record.Remove('WaitingFor'); $record.TurnStarted = [datetime]::UtcNow.ToString('o')
            Write-CheckRecord $recordPath $record
        }
        $env:PATH = (Split-Path -Parent $Sdk) + [IO.Path]::PathSeparator + $env:PATH
        Invoke-Native git @('-C', $Root, 'worktree', 'add', '--detach', $checkout, $Commit)
        $mainCheckout = Split-Path -Parent (Invoke-Native git @('-C', $Root, 'rev-parse', '--path-format=absolute', '--git-common-dir')).Trim()
        Invoke-ReleaseChecks $checkout $Sdk (Join-Path $mainCheckout '.nuget/packages')
        Invoke-Native git @('-C', $Root, 'worktree', 'remove', '--force', $checkout)
        $record.State = 'passed'; $record.Checked = [datetime]::UtcNow.ToString('o'); $record.Remove('Checkout')
        Write-CheckRecord $recordPath $record
        Write-Host "Release checks passed on $Commit."
    }
    catch {
        $record.State = 'failed'; $record.Error = "$_"; $record.Checked = [datetime]::UtcNow.ToString('o')
        if (!(Test-Path -LiteralPath $checkout)) { $record.Remove('Checkout') }
        Write-CheckRecord $recordPath $record
        throw
    }
    finally {
        $env:PATH = $originalPath
        Exit-ReleaseCheckTurn $turn
    }
}
# A newer push of the same branch makes checks of its older commits pointless; stop them so they do not slow the new run.
function Stop-SupersededChecks {
    param([string]$Root, [string]$Branch, [string]$Commit)
    $directory = Split-Path -Parent (Get-CheckRecordPath $Root $Commit)
    if (!(Test-Path -LiteralPath $directory)) { return }
    foreach ($file in Get-ChildItem -LiteralPath $directory -Filter '*.json') {
        $state = Get-CheckState $file.FullName
        if ($state.Branch -cne $Branch -or $state.Commit -ceq $Commit) { continue }
        if ($state.State -ne 'running') {
            # The newer commit replaces this one, so it will not be checked again: drop the copy an interrupted or
            # failed run left behind.
            Remove-StaleCheckCopy $Root $file.FullName
            continue
        }
        try { [Diagnostics.Process]::GetProcessById([int]$state.Pid).Kill($true) } catch { }
        $null = Get-Process -Id $state.Pid -ErrorAction SilentlyContinue | Wait-Process -Timeout 30 -ErrorAction SilentlyContinue
        $record = @{}; $state.PSObject.Properties | ForEach-Object { $record[$_.Name] = $_.Value }
        $record.State = 'superseded'
        if ($state.Checkout -and (Remove-CheckCopy $Root $state.Checkout)) { $record.Remove('Checkout') }
        Write-CheckRecord $file.FullName $record
        Write-Host "Stopped the release checks of $($state.Commit), which $Commit replaces."
    }
}
function Start-BackgroundChecks {
    param([string]$Root, [string]$Commit, [string]$Sdk, [string]$Branch)
    $recordPath = Get-CheckRecordPath $Root $Commit
    $log = [IO.Path]::ChangeExtension($recordPath, '.log')
    New-Item -ItemType Directory -Path (Split-Path -Parent $recordPath) -Force | Out-Null
    Remove-StaleCheckCopy $Root $recordPath
    Remove-Item -LiteralPath $recordPath -Force -ErrorAction SilentlyContinue
    $shell = (Get-Process -Id $PID).Path
    # The branch's copy of this script runs the checks, in a process that outlives this one. cmd writes its output and
    # errors to one log, in the order they happen.
    $script = Join-Path $Root 'scripts/ship.ps1'
    $command = "`"`"$shell`" -NoProfile -File `"$script`" -CheckCommit $Commit -Branch `"$Branch`" -Sdk `"$Sdk`" -CheckLog `"$log`" > `"$log`" 2>&1`""
    $process = Start-Process -FilePath $env:ComSpec -ArgumentList @('/d', '/s', '/c', $command) -WindowStyle Hidden -PassThru -WorkingDirectory $Root
    $deadline = [datetime]::UtcNow.AddSeconds(60)
    while ((Get-CheckState $recordPath).State -eq 'missing') {
        if ($process.HasExited -or [datetime]::UtcNow -ge $deadline) {
            $output = (Get-Content -LiteralPath $log -Tail 20 -ErrorAction SilentlyContinue) -join "`n"
            throw "The background release checks did not start. $output"
        }
        Start-Sleep -Milliseconds 500
    }
    return $log
}
function Get-SyncTree {
    param([string]$Root, [string]$Base, [string]$Master, [string]$Local)
    $merge = @(Invoke-Native git @('-C', $Root, 'merge-tree', '--write-tree', '--no-messages', "--merge-base=$Base", $Master, $Local))
    if (!$merge.Count -or $merge[0] -notmatch '^[a-f0-9]{40,64}$') { throw 'Git did not return a merged tree for local work.' }
    return $merge[0]
}
function Assert-SyncUntracked {
    param([string]$Root, [string]$Head, [string]$Backup, [string[]]$Paths, [string[]]$Selected)
    foreach ($path in $Paths) {
        & git -C $Root cat-file -e "${Head}:$path" 2>$null
        if ($LASTEXITCODE -eq 0 -and $Selected -notcontains $path) {
            $saved = Join-Path (Join-Path $Backup 'untracked') $path
            $savedHash = (Invoke-Native git @('-C', $Root, 'hash-object', "--path=$path", '--', $saved)).Trim()
            $remoteHash = (Invoke-Native git @('-C', $Root, 'rev-parse', "${Head}:$path")).Trim()
            if ($savedHash -cne $remoteHash) { throw "Untracked file conflicts with master: $path" }
        }
    }
}
function Sync-ShippedMaster {
    param([string]$Root, [string]$PublishedCommit, [string]$Destination, [string[]]$Selected = @())
    Invoke-Native git @('-C', $Root, 'fetch', '--no-recurse-submodules', 'origin', 'master') | Out-Null
    $remoteHead = (Invoke-Native git @('-C', $Root, 'rev-parse', 'origin/master')).Trim()
    Invoke-Native git @('-C', $Root, 'merge-base', '--is-ancestor', $PublishedCommit, $remoteHead) | Out-Null
    # A ship command can run in a detached/feature checkout. Update the checkout
    # that actually owns master, without switching or rewriting another branch.
    $masterRoot = $null; $candidate = $null
    foreach ($line in @(Invoke-Native git @('-C', $Root, 'worktree', 'list', '--porcelain'))) {
        if ($line.StartsWith('worktree ')) { $candidate = $line.Substring(9) }
        elseif ($line -ceq 'branch refs/heads/master') { $masterRoot = $candidate }
    }
    if (!$masterRoot) {
        & git -C $Root show-ref --verify --quiet refs/heads/master
        if ($LASTEXITCODE -eq 0) {
            Invoke-Native git @('-C', $Root, 'merge-base', '--is-ancestor', 'master', $remoteHead) | Out-Null
        }
        elseif ($LASTEXITCODE -ne 1) { throw 'Could not inspect local master.' }
        Invoke-Native git @('-C', $Root, 'fetch', '--no-recurse-submodules', 'origin', 'master:master') | Out-Null
        $syncedHead = (Invoke-Native git @('-C', $Root, 'rev-parse', 'master')).Trim()
        Invoke-Native git @('-C', $Root, 'merge-base', '--is-ancestor', $PublishedCommit, $syncedHead) | Out-Null
        return @{ Commit = $syncedHead; Checkout = $null; RecoveryStash = $null }
    }
    $masterRoot = [IO.Path]::GetFullPath($masterRoot)
    $base = (Invoke-Native git @('-C', $masterRoot, 'rev-parse', 'HEAD')).Trim()
    Invoke-Native git @('-C', $masterRoot, 'merge-base', '--is-ancestor', $base, $remoteHead) | Out-Null
    $dirty = @(Invoke-Native git @('-C', $masterRoot, 'status', '--porcelain', '--ignore-submodules=all'))
    $staged = @(Invoke-Native git @('-C', $masterRoot, 'diff', '--cached', '--name-only', '--ignore-submodules=none'))
    $stash = $null; $restored = $false
    $untracked = @(); $backup = Join-Path $Destination 'local-master-sync'
    try {
        if ($dirty.Count -or $staged.Count) {
            New-Item -ItemType Directory -Path $backup -Force | Out-Null
            # Save raw untracked bytes as well as Git's recovery snapshot. This
            # also handles new release files that already exist after the pull.
            $names = (Invoke-Native git @('-C', $masterRoot, 'ls-files', '--others', '--exclude-standard', '-z')) -join "`n"
            $untracked = @($names.Split([char]0, [StringSplitOptions]::RemoveEmptyEntries))
            foreach ($path in $untracked) {
                $source = [IO.Path]::GetFullPath($path, $masterRoot)
                if (!$source.StartsWith($masterRoot.TrimEnd('\', '/') + [IO.Path]::DirectorySeparatorChar, [StringComparison]::OrdinalIgnoreCase)) { throw 'Untracked path is outside the master checkout.' }
                $item = Get-Item -LiteralPath $source
                if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw "Cannot safely snapshot untracked link: $path" }
                $saved = Join-Path (Join-Path $backup 'untracked') $path
                New-Item -ItemType Directory -Path (Split-Path -Parent $saved) -Force | Out-Null
                Copy-Item -LiteralPath $source -Destination $saved
            }
            Invoke-Native git @('-C', $masterRoot, 'stash', 'push', '--include-untracked', '-m', "Before syncing verified release $PublishedCommit") | Out-Null
            $stash = (Invoke-Native git @('-C', $masterRoot, 'rev-parse', 'stash@{0}')).Trim()
            $stash | Set-Content -LiteralPath (Join-Path $backup 'recovery-stash.txt')
            # Merge worktree and index independently: unrelated staged edits stay
            # staged, and already-shipped edits disappear instead of reappearing.
            $workTree = Get-SyncTree $masterRoot $base $remoteHead $stash
            $indexTree = Get-SyncTree $masterRoot $base $remoteHead "$stash^2"
            Assert-SyncUntracked $masterRoot $remoteHead $backup $untracked $Selected
        }
        Invoke-Native git @('-C', $masterRoot, 'pull', '--ff-only', '--no-recurse-submodules', 'origin', 'master') | Out-Null
        $syncedHead = (Invoke-Native git @('-C', $masterRoot, 'rev-parse', 'HEAD')).Trim()
        if ($stash) {
            # Account for master advancing again between preflight and the pull.
            if ($syncedHead -cne $remoteHead) {
                $workTree = Get-SyncTree $masterRoot $base $syncedHead $stash
                $indexTree = Get-SyncTree $masterRoot $base $syncedHead "$stash^2"
                Assert-SyncUntracked $masterRoot $syncedHead $backup $untracked $Selected
            }
            Invoke-Native git @('-C', $masterRoot, 'restore', "--source=$workTree", '--staged', '--worktree', '--', '.') | Out-Null
            Invoke-Native git @('-C', $masterRoot, 'read-tree', $indexTree) | Out-Null
            foreach ($path in $untracked) {
                $saved = Join-Path (Join-Path $backup 'untracked') $path
                $target = Join-Path $masterRoot $path
                # For selected new source files, retain any edits made while the
                # release was building as a worktree diff against the new master.
                if (!(Test-Path -LiteralPath $target) -or $Selected -contains $path) {
                    New-Item -ItemType Directory -Path (Split-Path -Parent $target) -Force | Out-Null
                    Copy-Item -LiteralPath $saved -Destination $target
                }
            }
            $restored = $true
        }
        Invoke-Native git @('-C', $masterRoot, 'merge-base', '--is-ancestor', $PublishedCommit, 'HEAD') | Out-Null
        return @{ Commit = $syncedHead; Checkout = $masterRoot; RecoveryStash = $stash }
    }
    catch {
        $failure = $_
        # Preflight/network failures before advancing master can restore the exact
        # original index and worktree. Keep the stash even after a successful sync.
        $restoreFailure = ''
        if ($stash -and !$restored -and (Invoke-Native git @('-C', $masterRoot, 'rev-parse', 'HEAD')).Trim() -ceq $base) {
            try { Invoke-Native git @('-C', $masterRoot, 'stash', 'apply', '--index', $stash) | Out-Null }
            catch { $restoreFailure = " Automatic restoration also failed: $_" }
        }
        $recovery = if ($stash) { " Local work is saved in stash $stash and $backup." } else { '' }
        throw "Local master synchronization failed: $failure$recovery$restoreFailure"
    }
}
function Assert-ReleaseMetadata {
    param($Release, [string]$ExpectedVersion)
    if ($Release.tag_name -cne "v$ExpectedVersion" -or $Release.draft -or $Release.prerelease) {
        throw "The public updater feed does not expose stable v$ExpectedVersion."
    }
    $name = "BlackPearl-Setup-$ExpectedVersion-win-x64.exe"
    $installer = @($Release.assets | Where-Object name -CEQ $name)
    $checksums = @($Release.assets | Where-Object name -CEQ 'SHA256SUMS.txt')
    if ($installer.Count -ne 1 -or $installer[0].size -le 0 -or $installer[0].digest -cnotmatch '^sha256:[a-f0-9]{64}$' -or $checksums.Count -ne 1) {
        throw 'Missing installer, size, SHA-256 digest, or checksum asset.'
    }
    # Update installers carry only the files changed since an earlier version and are verified like the full one.
    $updates = @($Release.assets | Where-Object name -CMatch "^BlackPearl-Update-\d+\.\d+\.\d+-to-$([regex]::Escape($ExpectedVersion))-win-x64\.exe$")
    foreach ($update in $updates) {
        if ($update.size -le 0 -or $update.digest -cnotmatch '^sha256:[a-f0-9]{64}$') { throw "Missing size or SHA-256 digest for $($update.name)." }
    }
    # The file list lets later releases build update installers from this one and lets the app check its files.
    $files = @($Release.assets | Where-Object name -CEQ "BlackPearl-files-$ExpectedVersion-win-x64.txt")
    if ($files.Count -ne 1 -or $files[0].size -le 0 -or $files[0].digest -cnotmatch '^sha256:[a-f0-9]{64}$') { throw 'Missing file list, size, or SHA-256 digest.' }
    # The room service build that servers running deploy/blackpearl-update.sh install.
    $server = @($Release.assets | Where-Object name -CEQ "BlackPearl-Server-$ExpectedVersion-linux-x64.tar.gz")
    if ($server.Count -ne 1 -or $server[0].size -le 0 -or $server[0].digest -cnotmatch '^sha256:[a-f0-9]{64}$') { throw 'Missing room service build, size, or SHA-256 digest.' }
    $updates = @($updates) + $files + $server
    # Older WPF tags predate both Linux desktop packages.
    if ([version]$ExpectedVersion -ge [version]'0.3.198') {
        foreach ($linuxName in "BlackPearl-Setup-$ExpectedVersion-linux-x64.run", "blackpearl_${ExpectedVersion}_amd64.deb") {
            $linuxPackage = @($Release.assets | Where-Object name -CEQ $linuxName)
            if ($linuxPackage.Count -ne 1 -or $linuxPackage[0].size -le 0 -or $linuxPackage[0].digest -cnotmatch '^sha256:[a-f0-9]{64}$') {
                throw "Missing Linux package, size or SHA-256 digest for $linuxName."
            }
            $updates += $linuxPackage
        }
    }
    foreach ($asset in @($installer[0], $checksums[0]) + $updates) {
        $expected = "https://github.com/$repository/releases/download/v$ExpectedVersion/$($asset.name)"
        if ($asset.browser_download_url -cne $expected) { throw 'Unexpected release asset URL.' }
    }
    return @{ Installer = $installer[0]; Checksums = $checksums[0]; Updates = $updates }
}
function Assert-InstallerBytes {
    param([string]$InstallerPath, [string]$ChecksumPath, $Asset)
    $hash = (Get-FileHash -LiteralPath $InstallerPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ((Get-Item -LiteralPath $InstallerPath).Length -ne $Asset.size -or "sha256:$hash" -cne $Asset.digest) {
        throw 'Installer size or GitHub SHA-256 digest mismatch.'
    }
    Assert-PublishedDigest $ChecksumPath $Asset
    return $hash
}
# The other assets are not downloaded: GitHub's SHA-256 of the stored file, which the app checks every download
# against, must be the hash the build wrote to SHA256SUMS.txt.
function Assert-PublishedDigest {
    param([string]$ChecksumPath, $Asset)
    if ($Asset.digest -cnotmatch '^sha256:([a-f0-9]{64})$') { throw "Missing SHA-256 digest for $($Asset.name)." }
    $pattern = '(?m)^' + $Matches[1] + '\s+\*?' + [regex]::Escape($Asset.name) + '\s*$'
    if ((Get-Content -LiteralPath $ChecksumPath -Raw) -notmatch $pattern) { throw "SHA256SUMS.txt mismatch for $($Asset.name)." }
}
function Wait-ReleaseBuild {
    param([string]$ExpectedVersion, [string]$Commit, [datetime]$Deadline, [datetime]$PauseAt = [datetime]::MaxValue, [string]$Resume = '', [string]$Progress = '')
    $run = $null
    $lastStatus = ''
    # The build is read at least once, so a rerun that starts at its carried deadline still sees a finished build.
    while ($true) {
        if (!$run) {
            $runs = Get-PublicJson "$apiRoot/actions/runs?head_sha=$Commit&event=push&per_page=100"
            $run = $runs.workflow_runs | Where-Object {
                $_.head_branch -ceq "v$ExpectedVersion" -and $_.head_sha -ceq $Commit -and $_.name -ceq 'Build and release'
            } | Sort-Object run_attempt -Descending | Select-Object -First 1
        }
        else { $run = Get-PublicJson "$apiRoot/actions/runs/$($run.id)" }
        $status = if ($run) { "$($run.status) $($run.conclusion)" } else { 'Waiting for tag workflow' }
        if ($status -ne $lastStatus) { Write-Host $status; $lastStatus = $status }
        if ($run.status -eq 'completed') {
            if ($run.conclusion -ne 'success') { throw "Release build failed: $($run.html_url). Fix it before shipping a higher version; do not move the tag." }
            return $run
        }
        if ([datetime]::UtcNow -ge $Deadline) { break }
        Suspend-ShipWhenDue $PauseAt "$(if ($Progress) { "$Progress, but " })the v$ExpectedVersion tag build is still running ($($status.Trim()))" $Resume
        Start-Sleep -Seconds 20
    }
    throw "Timed out waiting for the tag build. Recheck with -VerifyOnly -Version $ExpectedVersion."
}
function Test-PublishedRelease {
    param([string]$ExpectedVersion, [string]$Destination, [datetime]$Deadline, [datetime]$PauseAt = [datetime]::MaxValue, [string]$Resume = '', [string]$Progress = '')
    $release = $null
    do {
        $release = Get-PublicJson "$apiRoot/releases/latest"
        if ($release.tag_name -ceq "v$ExpectedVersion") { break }
        if ([datetime]::UtcNow -ge $Deadline) { throw "Public latest release is $($release.tag_name), expected v$ExpectedVersion." }
        Suspend-ShipWhenDue $PauseAt "$(if ($Progress) { "$Progress, but " })the public latest release is still $($release.tag_name), not v$ExpectedVersion" $Resume
        Start-Sleep -Seconds 15
    } while ($true)
    $assets = Assert-ReleaseMetadata $release $ExpectedVersion
    $installerPath = Join-Path $Destination $assets.Installer.name
    $checksumPath = Join-Path $Destination 'SHA256SUMS.txt'
    Invoke-WebRequest -Uri $assets.Checksums.browser_download_url -OutFile $checksumPath -TimeoutSec 600 -MaximumRetryCount 4 -RetryIntervalSec 5
    Write-Host "Downloading $($assets.Installer.name) for verification…"
    Invoke-WebRequest -Uri $assets.Installer.browser_download_url -OutFile $installerPath -TimeoutSec 600 -MaximumRetryCount 4 -RetryIntervalSec 5
    $hash = Assert-InstallerBytes $installerPath $checksumPath $assets.Installer
    foreach ($update in $assets.Updates) { Assert-PublishedDigest $checksumPath $update }
    $url = "https://github.com/$repository/releases/tag/v$ExpectedVersion"
    $page = Invoke-WebRequest -Uri $url -TimeoutSec 60
    $links = Invoke-WebRequest -Uri "https://github.com/$repository/releases/expanded_assets/v$ExpectedVersion" -TimeoutSec 60
    foreach ($asset in @($assets.Installer, $assets.Checksums) + $assets.Updates) {
        if (!$links.Content.Contains("/releases/download/v$ExpectedVersion/$($asset.name)")) { throw 'Public release page is missing asset links.' }
    }
    if ($page.StatusCode -ne 200) { throw 'Public release page is unavailable.' }
    return @{ Version = $ExpectedVersion; Release = $url; Sha256 = $hash; Installer = $installerPath; Updates = @($assets.Updates | ForEach-Object { "$($_.name) ($([Math]::Round($_.size / 1MB, 1)) MB)" }) }
}


# Dot-sourcing exposes helpers for offline safety checks without starting a release.
if ($MyInvocation.InvocationName -eq '.') { return }
$root = Split-Path -Parent $PSScriptRoot
# Records and sync backups go to the main checkout, which outlives agent worktrees.
$mainRoot = Split-Path -Parent (Invoke-Native git @('-C', $root, 'rev-parse', '--path-format=absolute', '--git-common-dir')).Trim()
$originalPath = $env:PATH
# Agents used to read this output from a background completion notice. Several took that notice for the end of the work
# and stopped there without telling the user, and once left a deploy undone (AGENTS.md, "Shipping updates").
$nextStep = 'Next: tell the user now what this run did, as printed above, and carry on with anything else their request still needs, such as a deploy or a follow-up change. Shipping is one step of their request, not necessarily all of it.'
$paused = $null
Push-Location $root
try {
    if ($CheckCommit) {
        if ($CheckCommit -notmatch '^[a-f0-9]{40}$') { throw '-CheckCommit takes a full commit hash.' }
        Invoke-CheckRun $root $CheckCommit (Resolve-ShipSdk $root $Sdk) $Branch $CheckLog
        return
    }
    $remote = Invoke-Native git @('remote', 'get-url', 'origin')
    # The repository was Svovoniks/WatchRoom before its rename. GitHub still redirects that name, but only as long as no
    # new repository takes it, so a clone must name the repository releases are published to.
    if ($remote.Trim() -notmatch '^(https://github\.com/|git@github\.com:)Svovoniks/BlackPearl(?:\.git)?$') { throw 'origin must be the public Svovoniks/BlackPearl repository. A clone made before the rename needs: git remote set-url origin https://github.com/Svovoniks/BlackPearl.git' }
    Invoke-Native git @('fetch', '--no-recurse-submodules', 'origin', '--tags')
    $deadline = Get-ShipDeadline $Until $TimeoutMinutes
    $pauseAt = Get-ShipPauseAt $WaitMinutes
    if ($VerifyOnly) {
        if ($Version -notmatch '^\d+\.\d+\.\d+$') { throw '-VerifyOnly requires -Version major.minor.patch.' }
        $commit = (Invoke-Native git @('rev-parse', "v$Version^{commit}")).Trim()
    }
    elseif ($Status) {
        if ($Pr) { $pull = Invoke-GitHub "/pulls/$Pr" }
        else {
            $branch = (Invoke-Native git @('rev-parse', '--abbrev-ref', 'HEAD')).Trim()
            $pull = Find-BranchPullRequest $branch
            if (!$pull) { throw "No open pull request for branch $branch. Pass -Pr." }
        }
        $head = $pull.head.sha
        $local = Get-CheckState (Get-CheckRecordPath $root $head)
        $ci = Get-HeadCheckState (Invoke-GitHub "/actions/runs?head_sha=$head&per_page=100").workflow_runs $head
        $verdict = Get-ReviewVerdict (Get-PullRequestComments $pull.number)
        Write-Host "#$($pull.number) $($pull.title)"
        Write-Host "Head: $head"
        Write-Host "Release checks: $(Format-CheckProgress $local)$(if ((Format-CheckProgress $local) -eq 'running') { " since $(([datetimeoffset]$local.Started).ToLocalTime().ToString('yyyy-MM-dd HH:mm:ss zzz'))" })"
        if ($local.State -eq 'failed') {
            Write-Host "  $($local.Error)"
            Write-Host "  $(Format-CheckEvidence $local)"
            if ($local.Log -and (Test-Path -LiteralPath $local.Log)) { Get-Content -LiteralPath $local.Log -Tail 30 | ForEach-Object { Write-Host "  $_" } }
        }
        elseif ($local.State -in 'missing', 'interrupted', 'superseded') { Write-Host '  -Merge starts them in the background, or rerun ship.ps1 to start them.' }
        Write-Host "Workflow: $($ci.State) - $($ci.Detail)"
        Write-Host "Review: $(if (!$verdict) { 'none yet' } elseif ($verdict.Head -cne $head) { "covers an older head $($verdict.Head)" } else { "$($verdict.Verdict) ($($verdict.Url))" })"
        return
    }
    elseif ($Merge) {
        if ($Pr) { $pull = Invoke-GitHub "/pulls/$Pr" }
        else {
            $branch = (Invoke-Native git @('rev-parse', '--abbrev-ref', 'HEAD')).Trim()
            $pull = Find-BranchPullRequest $branch
            if (!$pull) { throw "No open pull request for branch $branch. Pass -Pr." }
        }
        if ($pull.state -ne 'open' -or $pull.draft -or $pull.base.ref -cne 'master' -or $pull.head.repo.full_name -cne $repository) {
            throw "Only an open, non-draft pull request from $repository into master can be shipped."
        }
        $number = $pull.number; $head = $pull.head.sha
        Invoke-Native git @('fetch', '--no-recurse-submodules', 'origin', "pull/$number/head")
        if ((Invoke-Native git @('rev-parse', 'FETCH_HEAD')).Trim() -cne $head) { throw 'The pull request head changed while it was being read. Rerun -Merge.' }
        $localRecord = Get-CheckRecordPath $root $head
        $checkFailureAdvice = 'Fix the failure, rerun ship.ps1, and request a re-review. If it is unrelated to this change, rerun ship.ps1 on the same head instead; the approval still covers it.'
        $local = Get-CheckState $localRecord
        if ($local.State -eq 'failed') { throw "Release checks failed on ${head}: $($local.Error) $(Format-CheckEvidence $local)$checkFailureAdvice" }
        Write-Host "Release checks on ${head}: $(Format-CheckProgress $local)"
        & git merge-base --is-ancestor origin/master $head
        if ($LASTEXITCODE -ne 0) { throw 'master advanced since this pull request was checked. Merge origin/master into the branch, rerun ship.ps1, and request a re-review.' }
        $approval = Assert-ReviewApproval (Get-PullRequestComments $number) $head
        $headVersion = Get-PropsVersion $root $head
        if ($NoRelease) {
            # An unreleased merge must not leave master claiming a version that was never published.
            if ($headVersion -cne (Get-PropsVersion $root 'origin/master')) { throw "The pull request sets version $headVersion. Merge it without -NoRelease, or drop the version change." }
            $mergeTitle = "$($pull.title) (#$number)"
            Write-Host "Merge #$number ($head) without a release, approved in $($approval.Url)"
        }
        else {
            $Version = $headVersion
            $latest = (Get-PublicJson "$apiRoot/releases/latest").tag_name -replace '^v', ''
            if ([version]$Version -le [version]$latest) { throw "The pull request ships $Version, but $latest is already published. Rerun ship.ps1 to raise the version, then request a re-review." }
            & git show-ref --verify --quiet "refs/tags/v$Version"
            if ($LASTEXITCODE -eq 0) { throw "Tag v$Version already exists. Rerun ship.ps1 with a higher -Version, then request a re-review." }
            $note = Get-ReleaseNote $pull.body
            if (!$note) { $note = $pull.title }
            $mergeTitle = "Release BlackPearl ${Version}: $note"
            Write-Host "Merge #$number ($head) as BlackPearl $Version, approved in $($approval.Url)"
        }
        if ($Plan) { Write-Host 'Preview complete. Nothing was merged, tagged, or released.'; return }
        $mergeResume = Format-ShipResume "./scripts/ship.ps1 -Merge$(if ($NoRelease) { ' -NoRelease' })$(if ($Pr) { " -Pr $Pr" })$(if ($Sdk) { " -Sdk '$($Sdk -replace "'", "''")'" })" $deadline $WaitMinutes
        # Wait for both the workflow and the local release checks on the head. Local checks that never finished, for
        # example because the computer restarted, start again here: in the background when this run has a wait limit, so
        # it can stop and be rerun while they run, otherwise in this run.
        $checks = $null; $localPassed = $false; $lastState = ''; $lastLocal = ''
        while ($true) {
            $local = Get-CheckState $localRecord
            if ((Format-CheckProgress $local) -ne $lastLocal) { $lastLocal = Format-CheckProgress $local; Write-Host "Release checks: $lastLocal" }
            if ($local.State -eq 'passed') { $localPassed = $true }
            elseif ($local.State -eq 'failed') { throw "Release checks failed on ${head}: $($local.Error) $(Format-CheckEvidence $local)$checkFailureAdvice" }
            elseif ($local.State -ne 'running' -and $pauseAt -ne [datetime]::MaxValue) {
                Write-Host "Release checks on $head started in the background, log $(Start-BackgroundChecks $root $head (Resolve-ShipSdk $root $Sdk) $pull.head.ref)"
                $local = Get-CheckState $localRecord
                $lastLocal = Format-CheckProgress $local
            }
            elseif ($local.State -ne 'running') {
                Write-Host "Running the release checks on $head here..."
                # In a process of its own, so stopping it or a newer push of the branch cannot leave the record running.
                & (Get-Process -Id $PID).Path -NoProfile -File (Join-Path $root 'scripts/ship.ps1') -CheckCommit $head -Branch $pull.head.ref -Sdk (Resolve-ShipSdk $root $Sdk)
                $local = Get-CheckState $localRecord
                if ($local.State -eq 'failed') { throw "Release checks failed on ${head}: $($local.Error) $(Format-CheckEvidence $local)$checkFailureAdvice" }
                if ($local.State -ne 'passed') { throw "Release checks on $head ended without a result ($($local.State)). Rerun -Merge to run them again." }
                $localPassed = $true
            }
            if (!$checks) {
                $state = Get-HeadCheckState (Invoke-GitHub "/actions/runs?head_sha=$head&per_page=100").workflow_runs $head
                if ($state.Detail -ne $lastState) { Write-Host "Pull request checks: $($state.Detail)"; $lastState = $state.Detail }
                if ($state.State -eq 'failure') { throw "$($state.Detail). Fix the failure, or rerun the failed jobs only if the failure is unrelated to this change, then rerun -Merge." }
                if ($state.State -eq 'success') { $checks = $state }
            }
            if ($checks -and $localPassed) { break }
            if ([datetime]::UtcNow -ge $deadline) { throw 'Timed out waiting for the pull request and release checks. Rerun -Merge.' }
            $waiting = @(@($(if (!$localPassed) { "release checks $(Format-CheckProgress $local)" }), $(if (!$checks) { "pull request checks $lastState" })) | Where-Object { $_ }) -join ' and '
            Suspend-ShipWhenDue $pauseAt "#$number is not merged yet, waiting for $waiting" $mergeResume
            Start-Sleep -Seconds 20
        }
        # Merge only the exact reviewed head, and only while it still contains master.
        Invoke-Native git @('fetch', '--no-recurse-submodules', 'origin', 'master')
        & git merge-base --is-ancestor origin/master $head
        if ($LASTEXITCODE -ne 0) { throw 'master advanced while waiting for checks. Merge origin/master into the branch, rerun ship.ps1, and request a re-review.' }
        # The reviewer may have withdrawn approval while CI ran.
        $approval = Assert-ReviewApproval (Get-PullRequestComments $number) $head
        $merged = Invoke-GitHub "/pulls/$number/merge" -Method Put -Body @{
            merge_method = 'squash'; sha = $head
            commit_title = $mergeTitle
            commit_message = "Reviewed and merged in #$number."
        }
        $commit = $merged.sha
        try {
            Invoke-Native git @('fetch', '--no-recurse-submodules', 'origin', 'master')
            Invoke-Native git @('merge-base', '--is-ancestor', $commit, 'origin/master') | Out-Null
            if ((Invoke-Native git @('rev-parse', "$commit^{tree}")).Trim() -cne (Invoke-Native git @('rev-parse', "$head^{tree}")).Trim()) {
                throw "The merged tree differs from the reviewed head $head, so it was not tagged."
            }
            if (!$NoRelease) {
                Invoke-Native git @('tag', '-a', "v$Version", $commit, '-m', "BlackPearl ${Version}: $note")
                Invoke-Native git @('push', 'origin', "v$Version")
            }
        }
        catch {
            # Rerunning -Merge cannot help once the pull request is merged.
            $recover = if ($NoRelease) { 'Inspect master.' } else { "If v$Version is not on GitHub and $commit has the reviewed head's tree, tag $commit as v$Version, push the tag, and run -VerifyOnly -Version $Version. Otherwise ship a higher version once master is correct." }
            throw "Pull request #$number is merged as $commit, but finishing failed: $_ $recover"
        }
        try { Invoke-GitHub "/git/refs/heads/$($pull.head.ref)" -Method Delete | Out-Null }
        catch { Write-Warning "Could not delete merged branch $($pull.head.ref): $($_.Exception.Message)" }
        if ($NoRelease) {
            $record = Join-Path $mainRoot ('artifacts/merge-' + $number + '-' + [guid]::NewGuid().ToString('N'))
            New-Item -ItemType Directory -Path $record -Force | Out-Null
            try { $synced = Sync-ShippedMaster $root $commit $record }
            catch { throw "Pull request #$number is merged as $commit, but local master was not synchronized. $_" }
            Write-Host "Merged #$number without a release: $commit"
            Write-Host "Local master synchronized: $($synced.Commit)"
            Write-Host $nextStep
            return
        }
    }
    else {
        # Open or update the pull request for this worktree's branch.
        $branch = (Invoke-Native git @('rev-parse', '--abbrev-ref', 'HEAD')).Trim()
        if ($branch -in 'HEAD', 'master') { throw 'Ship from a feature branch in your own worktree, not from master or a detached HEAD.' }
        $gitDir = (Invoke-Native git @('rev-parse', '--path-format=absolute', '--git-dir')).Trim()
        $commonDir = (Invoke-Native git @('rev-parse', '--path-format=absolute', '--git-common-dir')).Trim()
        if ($gitDir -eq $commonDir) { throw 'Agents ship from a linked worktree: git worktree add -b <branch> <path> origin/master.' }
        if (@(Invoke-Native git @('status', '--porcelain', '--untracked-files=no')).Count) { throw 'Commit or discard tracked changes first; only committed work is reviewed and shipped.' }
        & git merge-base --is-ancestor origin/master HEAD
        if ($LASTEXITCODE -ne 0) { throw 'The branch does not contain the latest origin/master. Merge it (git merge origin/master), resolve conflicts, and rerun.' }
        $changed = @(Invoke-Native git @('diff', '--name-only', '--no-renames', 'origin/master', 'HEAD'))
        if (!$changed.Count) { throw 'The branch has no changes from origin/master.' }
        # Deleting a file adds no content, so removals skip the path rules.
        @(Invoke-Native git @('diff', '--name-only', '--no-renames', '--diff-filter=d', 'origin/master', 'HEAD')) | ForEach-Object { $null = Assert-ShipPathName $_ }
        $untracked = @(Invoke-Native git @('ls-files', '--others', '--exclude-standard'))
        if ($untracked.Count) { Write-Warning "Untracked files are not shipped: $($untracked -join ', ')" }
        $existing = Find-BranchPullRequest $branch
        if (!$existing -and !$Message -and !$NoRelease) { throw 'Pass -Message with the release note users will read.' }
        if (!$existing -and !$Message -and !$Title) { throw 'Pass -Title for the pull request.' }
        if (!$existing -and !$BodyFile) { throw 'Pass -BodyFile with the pull request description for the reviewer.' }
        $latest = (Get-PublicJson "$apiRoot/releases/latest").tag_name -replace '^v', ''
        $branchVersion = Get-PropsVersion $root 'HEAD'
        if ($NoRelease) {
            if ($branchVersion -cne (Get-PropsVersion $root 'origin/master')) { throw 'A change that is not released keeps the version from master.' }
            $Version = $branchVersion
        }
        else {
            $Version = Get-PullRequestVersion $Version $latest (Get-PropsVersion $root 'origin/master') $branchVersion
            & git show-ref --verify --quiet "refs/tags/v$Version"
            if ($LASTEXITCODE -eq 0) { throw "Tag v$Version already exists. Choose a higher version." }
        }
        Write-Host "$(if ($existing) { "Update #$($existing.number)" } else { 'Open a pull request' }) for $branch $(if ($NoRelease) { 'without a release' } else { "as BlackPearl $Version" }) with these files:"
        $changed | ForEach-Object { Write-Host "  $_" }
        if ($Plan) { Write-Host 'Preview complete. No files, commits, branches, or pull requests changed.'; return }
        $Sdk = Resolve-ShipSdk $root $Sdk
        if ($branchVersion -cne $Version) {
            $propsPath = Join-Path $root 'Directory.Build.props'
            $props = Get-Content -LiteralPath $propsPath -Raw
            if ([regex]::Matches($props, '<Version>[^<]+</Version>').Count -ne 1) { throw 'Expected exactly one Version property.' }
            [IO.File]::WriteAllText($propsPath, [regex]::Replace($props, '<Version>[^<]+</Version>', "<Version>$Version</Version>"))
            Invoke-Native git @('commit', '--quiet', '-m', "Set version $Version", '--', 'Directory.Build.props')
        }
        $head = (Invoke-Native git @('rev-parse', 'HEAD')).Trim()
        # Push first, so the workflow and the review start at once; the release checks run here meanwhile and -Merge
        # waits for them.
        Invoke-Native git @('push', '--set-upstream', 'origin', "HEAD:refs/heads/$branch")
        $summary = if ($BodyFile) { Get-Content -LiteralPath $BodyFile -Raw } else { Get-PullRequestSummary $existing.body }
        $note = if ($NoRelease) { 'Not released.' } elseif ($Message) { $Message } else { Get-ReleaseNote $existing.body }
        $body = Format-PullRequestBody $summary $note $(if ($NoRelease) { 'none' } else { $Version })
        $prTitle = if ($Title) { $Title } elseif ($existing) { $existing.title } elseif ($Message.Length -le 100) { $Message } else { $Message.Substring(0, 99) + '…' }
        $pull = if ($existing) { Invoke-GitHub "/pulls/$($existing.number)" -Method Patch -Body @{ title = $prTitle; body = $body } }
        else { Invoke-GitHub '/pulls' -Method Post -Body @{ title = $prTitle; head = $branch; base = 'master'; body = $body } }
        Stop-SupersededChecks $root $branch $head
        $local = Get-CheckState (Get-CheckRecordPath $root $head)
        if ($local.State -in 'passed', 'running') { $checksNote = "release checks $($local.State) already" }
        elseif (!$IsWindows -and $body.Contains('<!-- blackpearl-windows-check -->')) {
            $checksNote = 'Windows checks requested on Actions. Verify and copy the passed record for this head before -Merge (see UPDATES.md).'
        }
        else { $checksNote = "release checks running in the background, log $(Start-BackgroundChecks $root $head $Sdk $branch)" }
        Write-Host "Pull request: $($pull.html_url)"
        Write-Host "Head: $head ($(if ($NoRelease) { 'not released' } else { "BlackPearl $Version" }); $checksNote)"
        Write-Host "Next: ask a separate reviewer agent now to review #$($pull.number) at $head with the review-pr skill (.claude/skills/review-pr/SKILL.md)."
        Write-Host 'The release checks and the workflow run during the review. ship.ps1 -Status shows them, the review verdict, and any failure.'
        Write-Host "Fix what fails or what the reviewer finds and rerun this script until it approves, then run ship.ps1 -Merge$(if ($NoRelease) { ' -NoRelease' }) in the foreground; it waits for the checks, and when it stops early it names the command to run next."
        return
    }
    $record = Join-Path $mainRoot ('artifacts/ship-' + $Version + '-' + [guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Path $record | Out-Null
    # After a merge only -VerifyOnly can carry on; -Merge refuses the merged pull request.
    $verifyResume = Format-ShipResume "./scripts/ship.ps1 -VerifyOnly -Version $Version" $deadline $WaitMinutes
    $progress = if ($Merge) { "#$number is merged as $commit and tagged v$Version" } else { '' }
    $run = Wait-ReleaseBuild $Version $commit $deadline $pauseAt $verifyResume $progress
    $result = Test-PublishedRelease $Version $record $deadline $pauseAt $verifyResume $progress
    $result.Actions = $run.html_url
    $result.Commit = $commit
    $result | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $record 'verified.json')
    try { $result.LocalMaster = Sync-ShippedMaster $root $commit $record }
    catch { throw "Release v$Version is publicly verified, but local master was not synchronized. $_" }
    $result | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $record 'verified.json')
    $outcome = if ($VerifyOnly) { 'Verified existing release' } else { 'Shipped' }
    Write-Host "$outcome BlackPearl ${Version}: $($result.Release)"
    Write-Host "Actions: $($run.html_url)"
    Write-Host "Verified SHA-256: $($result.Sha256)"
    Write-Host "Verified file list, room service build and update installers: $(if ($result.Updates.Count) { $result.Updates -join ', ' } else { 'none' })"
    Write-Host "Verification record: $record"
    Write-Host "Local master synchronized: $($result.LocalMaster.Commit)"
    Write-Host $nextStep
}
catch {
    if ($_.Exception -is [ShipPausedException]) {
        $paused = $_.Exception.Message
        # A stopped verification has written nothing to its record yet; the run that finishes makes its own.
        if ($record -and (Test-Path -LiteralPath $record) -and !(Get-ChildItem -LiteralPath $record -Force)) { Remove-Item -LiteralPath $record }
    }
    else {
        if ($Merge -and $Version) { Write-Warning "If v$Version was pushed, recheck with -VerifyOnly -Version $Version. Never move a published tag." }
        if ($Merge -or $VerifyOnly) { Write-Warning 'Next: tell the user which step failed and why, then recover as described here. Do not leave this failure unreported.' }
        throw
    }
}
finally { $env:PATH = $originalPath; Pop-Location }
# Exit code 3: still waiting, not failed. The message names the command that continues.
if ($paused) { Write-Host $paused; exit 3 }
