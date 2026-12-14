<#
.SYNOPSIS
  Installs Sauron for the current user (no admin needed).

.DESCRIPTION
  - Copies sauron.exe to %LOCALAPPDATA%\Programs\Sauron. From a packaged folder (made by
    scripts\package.ps1) the exe next to this script is used and Rust is not needed; from
    the repo it builds the release first, so a copy running at login never locks
    target\release while you develop.
  - Adds a Start menu shortcut (Windows Search can find it; you can pin it to the taskbar).
  - -Autostart registers "Launch at login" (HKCU Run, starts hidden in the taskbar/tray).
    An existing registration is re-pointed at the installed copy.
  - Starts Sauron in the background unless -NoLaunch.
  Settings stay in %APPDATA%\Sauron and are never touched.

.EXAMPLE
  .\scripts\install.ps1 -Autostart
.EXAMPLE
  .\scripts\install.ps1 -Uninstall
#>
param([switch]$Autostart, [switch]$NoLaunch, [switch]$Uninstall)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$dest = Join-Path $env:LOCALAPPDATA 'Programs\Sauron'
$exe = Join-Path $dest 'sauron.exe'
$runKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
$shortcut = Join-Path ([Environment]::GetFolderPath('Programs')) 'Sauron.lnk'

function Stop-Sauron {
    Get-Process sauron -ErrorAction SilentlyContinue | ForEach-Object {
        $_ | Stop-Process -Force
        $_.WaitForExit()
    }
}

if ($Uninstall) {
    Stop-Sauron
    Remove-ItemProperty -Path $runKey -Name Sauron -ErrorAction SilentlyContinue
    Remove-Item $shortcut -ErrorAction SilentlyContinue
    Remove-Item $dest -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host "Sauron uninstalled. Settings remain in $env:APPDATA\Sauron."
    return
}

$packaged = Join-Path $PSScriptRoot 'sauron.exe'
if (Test-Path $packaged) {
    $source = $packaged
    Write-Host "Installing the packaged $((Get-Item $packaged).VersionInfo.FileVersion)..."
} else {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        $env:Path = "$HOME\.cargo\bin;$env:Path"
    }
    Write-Host 'Building release...'
    # cargo reports progress on stderr; Windows PowerShell would treat that as an error under 'Stop'.
    $ErrorActionPreference = 'Continue'
    & cargo build --release --manifest-path (Join-Path $repo 'Cargo.toml') 2>&1 | ForEach-Object { "$_" } | Where-Object { $_ -match 'error|warning|Finished' }
    $buildExit = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($buildExit -ne 0) { throw 'cargo build failed' }
    $source = Join-Path $repo 'target\release\sauron.exe'
}

Stop-Sauron
New-Item -ItemType Directory -Force $dest | Out-Null
Copy-Item $source $exe -Force

$shell = New-Object -ComObject WScript.Shell
$link = $shell.CreateShortcut($shortcut)
$link.TargetPath = $exe
$link.WorkingDirectory = $dest
$link.Description = 'Sauron: the Eye-shaped launcher'
$link.Save()

$registered = Get-ItemProperty -Path $runKey -Name Sauron -ErrorAction SilentlyContinue
if ($Autostart -or $registered) {
    Set-ItemProperty -Path $runKey -Name Sauron -Value "`"$exe`" --hidden"
    Write-Host 'Launch at login: on'
}

if (-not $NoLaunch) {
    Start-Process $exe -ArgumentList '--hidden'
    Write-Host 'Sauron is running in the taskbar and tray. Press Alt+Space to summon the Eye.'
}
Write-Host "Installed to $exe"
