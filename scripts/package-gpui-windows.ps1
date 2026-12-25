#Requires -Version 7.0
# Assemble a local, portable x64 preview. Never pull binaries, register file
# associations, or include project files and development data in the archive.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$MediaDirectory,
    [string]$Exe,
    [string]$Output
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$project = Join-Path $root 'src/BlackPearl.Gpui'
if (!$Exe) { $Exe = Join-Path $project 'target/debug/blackpearl.exe' }
if (!$Output) { $Output = Join-Path $root 'artifacts/BlackPearl-GPUI-win-x64.zip' }
$Output = [IO.Path]::GetFullPath($Output)
if ([IO.Path]::GetExtension($Output) -ne '.zip') { throw 'Choose a .zip output file.' }

function Test-WindowsX64([string]$Path) {
    $stream = [IO.BinaryReader]::new([IO.File]::OpenRead($Path))
    try {
        if ($stream.ReadUInt16() -ne 0x5A4D) { return $false }
        $stream.BaseStream.Position = 0x3c
        $stream.BaseStream.Position = $stream.ReadUInt32()
        return $stream.ReadUInt32() -eq 0x4550 -and $stream.ReadUInt16() -eq 0x8664
    } finally { $stream.Dispose() }
}

$files = [ordered]@{
    'blackpearl.exe' = $Exe
    'libmpv-2.dll' = Join-Path $MediaDirectory 'libmpv-2.dll'
    'ffprobe.exe' = Join-Path $MediaDirectory 'ffprobe.exe'
    'ffmpeg.exe' = Join-Path $MediaDirectory 'ffmpeg.exe'
    'README.md' = Join-Path $project 'README.md'
    'LICENSE-gpui' = Join-Path $project 'LICENSE-gpui'
}
foreach ($entry in $files.GetEnumerator()) {
    if (!(Test-Path -LiteralPath $entry.Value -PathType Leaf)) { throw "Missing $($entry.Value)" }
    if ($entry.Key -match '\.(exe|dll)$' -and !(Test-WindowsX64 $entry.Value)) {
        throw "$($entry.Key) must be a Windows x64 binary."
    }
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
