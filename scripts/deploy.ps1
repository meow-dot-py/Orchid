<#
.SYNOPSIS
  Build Orchid and copy orchid.exe into a Home folder (spec 03 §1).

.DESCRIPTION
  Home holds orchid.exe, engine\, models\, Profile\ and Sessions\. A deploy
  only replaces orchid.exe; sessions, models and Profile are never touched.

.EXAMPLE
  .\scripts\deploy.ps1 -Home ..\Orchid-Home
  $env:ORCHID_HOME = 'C:\path\to\Orchid-Home'; .\scripts\deploy.ps1
#>
[CmdletBinding()]
param(
    [Alias('Home')]
    [string]$HomePath = $env:ORCHID_HOME,
    [switch]$SkipFrontend,
    [switch]$SkipBuild,
    [switch]$SkipShortcut
)

$ErrorActionPreference = 'Stop'
$repo = Resolve-Path (Join-Path $PSScriptRoot '..')

if (-not $HomePath) {
    throw 'No Home given. Use -Home <dir> or set ORCHID_HOME.'
}
New-Item -ItemType Directory -Force -Path $HomePath | Out-Null
$HomePath = (Resolve-Path $HomePath).Path
$repoPrefix = $repo.Path.TrimEnd('\') + '\'
if (($HomePath.TrimEnd('\') + '\').StartsWith($repoPrefix, [StringComparison]::OrdinalIgnoreCase)) {
    throw "Home must be outside the repository ($repo): user data never lives in the source tree."
}

$exeTarget = Join-Path $HomePath 'orchid.exe'
$running = Get-Process orchid -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exeTarget }
if ($running) {
    throw "Orchid is running from $exeTarget. Close it before deploying."
}

if (-not $SkipBuild) {
    Push-Location $repo
    try {
        if (-not $SkipFrontend) {
            Push-Location frontend
            try {
                if (-not (Test-Path node_modules)) { npm.cmd ci; if ($LASTEXITCODE) { throw 'npm ci failed' } }
                npm.cmd run build; if ($LASTEXITCODE) { throw 'frontend build failed' }
            } finally { Pop-Location }
        }
        cargo build --release; if ($LASTEXITCODE) { throw 'cargo build failed' }
    } finally { Pop-Location }
}

foreach ($dir in 'engine', 'models', 'Profile', 'Sessions') {
    New-Item -ItemType Directory -Force -Path (Join-Path $HomePath $dir) | Out-Null
}
Copy-Item -Force (Join-Path $repo 'target\release\orchid.exe') $exeTarget

# A Keiki drive (portable.flag) leaves no trace on the PC: no shortcut there.
if (-not $SkipShortcut -and -not (Test-Path (Join-Path $HomePath 'portable.flag'))) {
    $startMenuDir = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'
    if (Test-Path $startMenuDir) {
        $shortcutPath = Join-Path $startMenuDir 'Orchid.lnk'
        $shell = New-Object -ComObject WScript.Shell
        $sc = $shell.CreateShortcut($shortcutPath)
        $sc.TargetPath = $exeTarget
        $sc.WorkingDirectory = $HomePath
        $sc.Description = 'Orchid Local AI Studio'
        $sc.IconLocation = "$exeTarget,0"
        $sc.Save()
        # orchid.exe is a GUI program: PowerShell doesn't wait for it, so
        # $LASTEXITCODE would be stale. Wait and read the real exit code.
        $stamp = Start-Process -FilePath $exeTarget -ArgumentList '--set-shortcut-appid', "`"$shortcutPath`"" -Wait -PassThru -NoNewWindow
        if ($stamp.ExitCode -ne 0) { Write-Warning "Failed stamping AppUserModelID on $shortcutPath" }
        else { Write-Host "Updated Start Menu shortcut: $shortcutPath" }
    }
}

$engine = Join-Path $HomePath 'engine\llama\llama-server.exe'
Write-Host "Deployed $exeTarget"
if (-not (Test-Path $engine)) {
    Write-Warning "No llama-server at $engine. Put the Vulkan build of llama.cpp in engine\llama\."
}
