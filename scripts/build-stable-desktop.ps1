#Requires -Version 7
# Build the production channel only. Tests and development launches use isolated profiles.
param([switch]$RequireProviders)
$ErrorActionPreference = 'Stop'
Push-Location (Split-Path -Parent $PSScriptRoot)
try {
    $version = ([xml](Get-Content Directory.Build.props -Raw)).Project.PropertyGroup.Version
    if ($env:APP_VERSION -and $env:APP_VERSION -cne $version) { throw 'The build version does not match Directory.Build.props.' }
    if ($RequireProviders) {
        if (![string]::IsNullOrWhiteSpace($env:BLACKPEARL_TMDB_KEY_FILE)) {
            if ([string]::IsNullOrWhiteSpace([IO.File]::ReadAllText($env:BLACKPEARL_TMDB_KEY_FILE))) { throw 'TMDB key file is empty.' }
        } elseif ([string]::IsNullOrWhiteSpace($env:BLACKPEARL_TMDB_API_KEY)) { throw 'TMDB is required for packaged releases.' }
        if (!$env:BLACKPEARL_OPENSUBTITLES_API_KEY -and !$env:BLACKPEARL_OPENSUBTITLES_KEY_FILE) {
            Write-Warning 'No bundled OpenSubtitles key. Online subtitles will require a personal key.'
        }
        if (!$env:BLACKPEARL_DESKTOP_SENTRY_DSN) { Write-Warning 'Crash reporting is disabled.' }
    }
    cargo build --release --locked --features stable-desktop --manifest-path src/BlackPearl.Gpui/Cargo.toml
    if ($LASTEXITCODE) { throw 'Rust desktop build failed.' }
} finally { Pop-Location }
