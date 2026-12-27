#Requires -Version 7.0
# Offline checks for the Windows media download cache. Keep the real cache untouched.
. (Join-Path $PSScriptRoot 'prepare-gpui-windows.ps1')
$cache = [IO.Directory]::CreateDirectory((Join-Path $PSScriptRoot "../.tools/download-checks-$([guid]::NewGuid())")).FullName
$raw = 'https://raw.example/commit/notice'
$api = 'https://api.example/contents/notice?ref=commit'
$digest = 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad' # abc

function Start-Sleep($Seconds) { $waits.Add($Seconds) }
function Invoke-WebRequest($Uri, $Headers, $OutFile, $TimeoutSec) {
    if (Test-Path -LiteralPath $OutFile) { throw 'A partial response survived the retry' }
    if (($Uri -eq $api) -ne ($Headers.Accept -eq 'application/vnd.github.raw+json')) { throw 'Wrong media type' }
    $reply = $Replies[$requests.Count]
    $requests.Add($Uri)
    if ($reply -is [int]) {
        [IO.File]::WriteAllText($OutFile, 'partial')
        $response = [Net.Http.HttpResponseMessage]::new($reply)
        throw [Microsoft.PowerShell.Commands.HttpResponseException]::new("HTTP $reply", $response)
    }
    [IO.File]::WriteAllText($OutFile, $reply)
}

function Test-Download($Name, [object[]]$Replies, [string[]]$Expected, $Failure = '', $Fallback = $api) {
    $requests = [Collections.Generic.List[string]]::new()
    $waits = [Collections.Generic.List[int]]::new()
    try {
        $path = Get-VerifiedInput $raw $digest $Fallback
        if ($Failure) { throw "FAIL $Name (expected $Failure)" }
        if ($path -ne (Join-Path $cache 'notice')) { throw "FAIL $Name (wrong cache key)" }
    } catch {
        if (!$Failure -or $_.Exception.Message -notlike "$Failure*") { throw }
    }
    if (($requests -join ',') -ne ($Expected -join ',')) { throw "FAIL $Name (requests $requests)" }
    $delays = 2, 4, 8, 16 | Select-Object -First ([Math]::Max(0, $Expected.Count - 1))
    if (($waits -join ',') -ne ($delays -join ',')) { throw "FAIL $Name (delays $waits)" }
    if (Get-ChildItem -LiteralPath $cache -Filter '*.partial') { throw "FAIL $Name (partial file left behind)" }
    Write-Host "PASS $Name"
}

try {
    Test-Download '503 uses the Contents API' @(503, 'abc') @($raw, $api)
    Test-Download 'verified cache avoids the network' @() @()
    $file = Join-Path $cache 'notice'
    [IO.File]::WriteAllText($file, 'damaged')
    Test-Download 'reject a corrupt cache entry' @() @() 'Unexpected SHA-256'
    Remove-Item -LiteralPath $file
    Test-Download 'reject corrupt fallback bytes' @(503, 'bad') @($raw, $api) 'Unexpected download'
    Test-Download 'permanent failure stops immediately' @(404) @($raw) 'HTTP 404'
    Test-Download 'bound retries without a fallback' @(503, 503, 503, 503, 503) @($raw, $raw, $raw, $raw, $raw) 'HTTP 503' ''
    Test-Download 'API rate limit returns to original source' @(503, 403, 'abc') @($raw, $api, $raw)
} finally {
    Remove-Item -LiteralPath $cache -Force -Recurse
}
