#Requires -Version 7.0
# Build an isolated, per-user GPUI installer. Leave the installed WPF product alone.
[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$MediaDirectory,
    [string]$Exe,
    [string]$Compiler = 'ISCC.exe',
    [string]$OutputFolder
)
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
if (!$Exe) { $Exe = Join-Path $root 'src/BlackPearl.Gpui/target/release/blackpearl.exe' }
if (!$OutputFolder) { $OutputFolder = Join-Path $root 'artifacts' }
$version = ([xml](Get-Content -Raw (Join-Path $root 'Directory.Build.props'))).Project.PropertyGroup.Version
$stage = [IO.Directory]::CreateTempSubdirectory('BlackPearl-setup-')
try {
    $archive = Join-Path $stage.FullName 'app.zip'
    & (Join-Path $PSScriptRoot 'package-gpui-windows.ps1') -MediaDirectory $MediaDirectory -Exe $Exe -Output $archive
    $app = Join-Path $stage.FullName 'app'
    [IO.Compression.ZipFile]::ExtractToDirectory($archive,$app)
    $associations = Join-Path $stage.FullName 'associations.iss'
    $extensions = 'mkv','mp4','m4v','avi','mov','webm','mpeg','mpg','ts','m2ts','wmv','flv','ogv'
    $entries = foreach ($ext in $extensions) {
        'Root: HKCU; Subkey: "Software\Classes\.' + $ext + '\OpenWithProgids"; ValueType: string; ValueName: "BlackPearl.GPUI.Video"; ValueData: ""; Flags: uninsdeletevalue'
        'Root: HKCU; Subkey: "Software\BlackPearl-GPUI\Capabilities\FileAssociations"; ValueType: string; ValueName: ".' + $ext + '"; ValueData: "BlackPearl.GPUI.Video"'
    }
    Set-Content -LiteralPath $associations -Value $entries -Encoding utf8
    $out = [IO.Directory]::CreateDirectory([IO.Path]::GetFullPath($OutputFolder)).FullName
    & $Compiler "/DAppVersion=$version" "/DAppFiles=$app" "/DOutputFolder=$out" "/DAssociations=$associations" (Join-Path $root 'packaging/BlackPearl-Gpui.iss')
    if ($LASTEXITCODE -ne 0) { throw "Inno Setup failed ($LASTEXITCODE)." }
    Get-FileHash -LiteralPath (Join-Path $out "BlackPearl-GPUI-Setup-$version-win-x64.exe")
} finally {
    Remove-Item -Recurse -Force -LiteralPath $stage.FullName
}
