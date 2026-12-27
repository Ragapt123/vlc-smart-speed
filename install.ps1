param(
    [switch]$UserEnv
)

$ErrorActionPreference = "Stop"
$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$distDir = Join-Path $scriptDir "dist"
$dllSrc = Join-Path $distDir "control\libsmart_speed_plugin.dll"

if (-not (Test-Path $dllSrc)) {
    throw "Plugin DLL not found at $dllSrc. Run 'cargo build --release' first."
}

if ($UserEnv) {
    [Environment]::SetEnvironmentVariable("VLC_PLUGIN_PATH", $distDir, "User")
    Write-Host "Set user VLC_PLUGIN_PATH = $distDir" -ForegroundColor Green
    Write-Host "Restart VLC, then enable: Tools -> Preferences -> All -> Interface -> Control interfaces -> Smart Speed"
    exit 0
}

$vlcPlugins = "C:\Program Files\VideoLAN\VLC\plugins"
$vlcControl = Join-Path $vlcPlugins "control"
$cacheGen = "C:\Program Files\VideoLAN\VLC\vlc-cache-gen.exe"

$isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
if (-not $isAdmin) {
    Write-Host "Not running as Administrator." -ForegroundColor Yellow
    Write-Host "Either:"
    Write-Host "  1) Re-run PowerShell as Administrator and run: .\install.ps1"
    Write-Host "  2) Or install without Admin rights using:     .\install.ps1 -UserEnv"
    exit 1
}

Copy-Item $dllSrc (Join-Path $vlcControl "libsmart_speed_plugin.dll") -Force
& $cacheGen $vlcPlugins
Write-Host "Installed libsmart_speed_plugin.dll to $vlcControl and refreshed VLC plugin cache." -ForegroundColor Green
Write-Host "Open VLC -> Tools -> Preferences -> All -> Interface -> Control interfaces -> check 'Smart Speed'."
