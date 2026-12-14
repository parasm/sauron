<#
.SYNOPSIS
  Builds a release and packs a portable, ready-to-run Sauron into dist\.

.DESCRIPTION
  Produces
    dist\Sauron-<version>-win-x64\      sauron.exe, install.ps1, README.md, LICENSE
    dist\Sauron-<version>-win-x64.zip   the same folder, zipped
    dist\SHA256SUMS.txt                 checksum of the zip
  sauron.exe is portable: run it from anywhere, settings live in %APPDATA%\Sauron.
  install.ps1 inside the folder adds a Start menu entry and (with -Autostart) launch at
  login, without needing Rust on the target machine.

  If Sauron is installed on this machine (%LOCALAPPDATA%\Programs\Sauron), the installed copy
  is then updated to the build just packaged and restarted, so the copy that launches at login
  never lags behind the latest package. -NoInstall skips that.

.EXAMPLE
  .\scripts\package.ps1
.EXAMPLE
  .\scripts\package.ps1 -NoBuild   # pack the existing target\release\sauron.exe
.EXAMPLE
  .\scripts\package.ps1 -NoInstall # pack only; leave the installed copy alone
#>
param([switch]$NoBuild, [switch]$NoInstall)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$manifest = Get-Content (Join-Path $repo 'Cargo.toml') -Raw
$version = [regex]::Match($manifest, '(?m)^version\s*=\s*"([^"]+)"').Groups[1].Value
if (-not $version) { throw 'could not read the version from Cargo.toml' }
$name = "Sauron-$version-win-x64"
$dist = Join-Path $repo 'dist'
$stage = Join-Path $dist $name
$zip = Join-Path $dist "$name.zip"
$exe = Join-Path $repo 'target\release\sauron.exe'

if (-not $NoBuild) {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        $env:Path = "$HOME\.cargo\bin;$env:Path"
    }
    Write-Host "Building Sauron $version (release)..."
    # cargo reports progress on stderr; Windows PowerShell would treat that as an error under 'Stop'.
    $ErrorActionPreference = 'Continue'
    & cargo build --release --manifest-path (Join-Path $repo 'Cargo.toml') 2>&1 | ForEach-Object { "$_" } | Where-Object { $_ -match 'error|warning|Finished' }
    $buildExit = $LASTEXITCODE
    $ErrorActionPreference = 'Stop'
    if ($buildExit -ne 0) { throw 'cargo build failed' }
}
if (-not (Test-Path $exe)) { throw "missing $exe (build first, or drop -NoBuild)" }

Remove-Item $stage -Recurse -Force -ErrorAction SilentlyContinue
Remove-Item $zip -Force -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null
Copy-Item $exe $stage
Copy-Item (Join-Path $repo 'scripts\install.ps1') $stage
Copy-Item (Join-Path $repo 'README.md') $stage
Copy-Item (Join-Path $repo 'LICENSE') $stage

# Entries are added one by one with '/' separators: both Compress-Archive and ZipFile::CreateFromDirectory
# on Windows PowerShell write backslashes, which non-Windows unzippers turn into odd file names.
Add-Type -AssemblyName System.IO.Compression
Add-Type -AssemblyName System.IO.Compression.FileSystem
$archive = [System.IO.Compression.ZipFile]::Open($zip, 'Create')
try {
    foreach ($f in Get-ChildItem $stage -File -Recurse) {
        $rel = $f.FullName.Substring($stage.Length + 1).Replace('\', '/')
        [System.IO.Compression.ZipFileExtensions]::CreateEntryFromFile($archive, $f.FullName, "$name/$rel", [System.IO.Compression.CompressionLevel]::Optimal) | Out-Null
    }
} finally {
    $archive.Dispose()
}
$hash = (Get-FileHash $zip -Algorithm SHA256).Hash.ToLower()
"$hash  $name.zip" | Set-Content (Join-Path $dist 'SHA256SUMS.txt') -Encoding ascii

$info = (Get-Item (Join-Path $stage 'sauron.exe')).VersionInfo
Write-Host ''
Write-Host "Packaged Sauron $version"
Write-Host ("  exe   {0,8:n1} MB  {1}  ({2} {3})" -f ((Get-Item $exe).Length / 1MB), (Join-Path $stage 'sauron.exe'), $info.FileDescription, $info.FileVersion)
Write-Host ("  zip   {0,8:n1} MB  {1}" -f ((Get-Item $zip).Length / 1MB), $zip)
Write-Host "  sha256 $hash"
Write-Host ''
Write-Host 'Run sauron.exe from the folder (portable), or run install.ps1 there for a Start menu entry and launch at login.'

# Keep the installed copy (the one HKCU Run starts at login) on the build just packaged.
$installed = Join-Path $env:LOCALAPPDATA 'Programs\Sauron\sauron.exe'
if (-not $NoInstall -and (Test-Path $installed)) {
    $packagedExe = Join-Path $stage 'sauron.exe'
    if ((Get-FileHash $installed).Hash -eq (Get-FileHash $packagedExe).Hash) {
        Write-Host 'The installed copy is already this build.'
    } else {
        Write-Host ''
        Write-Host 'Updating the installed copy...'
        & (Join-Path $stage 'install.ps1')
    }
}
