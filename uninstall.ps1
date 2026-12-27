$ErrorActionPreference = "Stop"
$vlcPlugins = "C:\Program Files\VideoLAN\VLC\plugins"
$dllDst = Join-Path $vlcPlugins "control\libsmart_speed_plugin.dll"
$cacheGen = "C:\Program Files\VideoLAN\VLC\vlc-cache-gen.exe"

$userEnv = [Environment]::GetEnvironmentVariable("VLC_PLUGIN_PATH", "User")
if ($userEnv -and $userEnv -like "*vlc-smart-speed*") {
    [Environment]::SetEnvironmentVariable("VLC_PLUGIN_PATH", $null, "User")
    Write-Host "Cleared user VLC_PLUGIN_PATH." -ForegroundColor Green
}

if (Test-Path $dllDst) {
    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $isAdmin) {
        Write-Host "Run PowerShell as Administrator to remove $dllDst." -ForegroundColor Yellow
        exit 1
    }
    Remove-Item $dllDst -Force
    & $cacheGen $vlcPlugins
    Write-Host "Removed $dllDst and refreshed VLC plugin cache." -ForegroundColor Green
} else {
    Write-Host "Nothing to remove from $vlcPlugins."
}
