param(
    [switch]$RemoveData
)

$ErrorActionPreference = "Stop"

# Check if VLC is running first so DLL files are not locked
$vlcProc = Get-Process vlc -ErrorAction SilentlyContinue
if ($vlcProc) {
    Write-Host "VLC is currently running (PID: $($vlcProc.Id -join ', ')). Please close VLC first and re-run .\uninstall.ps1." -ForegroundColor Yellow
    exit 1
}

$removedAny = $false

# 1. Remove per-user installer directory (%LOCALAPPDATA%\VLC-Smart-Speed)
$localInstall = Join-Path $env:LOCALAPPDATA "VLC-Smart-Speed"
$localPlugins = Join-Path $localInstall "plugins"
if (Test-Path $localInstall) {
    Remove-Item $localInstall -Recurse -Force
    Write-Host "Removed $localInstall" -ForegroundColor Green
    $removedAny = $true
}

# 2. Clear user VLC_PLUGIN_PATH if it points to Smart Speed
$userEnv = [Environment]::GetEnvironmentVariable("VLC_PLUGIN_PATH", "User")
if ($userEnv -and (
    $userEnv.TrimEnd('\') -ieq $localPlugins.TrimEnd('\') -or
    $userEnv -like "*vlc-smart-speed*" -or
    $userEnv -like "*VLC-Smart-Speed*"
)) {
    [Environment]::SetEnvironmentVariable("VLC_PLUGIN_PATH", $null, "User")
    Write-Host "Cleared user VLC_PLUGIN_PATH ($userEnv)" -ForegroundColor Green
    $removedAny = $true
}

# 3. Restore %APPDATA%\vlc\vlcrc (remove smart_speed extraintf & revert scaletempo defaults)
$vlcrc = Join-Path $env:APPDATA "vlc\vlcrc"
if (Test-Path $vlcrc) {
    $lines = Get-Content $vlcrc
    $changed = $false
    $out = foreach ($line in $lines) {
        if ($line -match '^extraintf=(.*)$') {
            $kept = @($Matches[1] -split ':' | Where-Object { $_ -and $_ -ne 'smart_speed' })
            if ($kept.Count -eq 0) {
                $changed = $true
                "#extraintf="
            } else {
                $joined = "extraintf=$($kept -join ':')"
                if ($joined -ne $line) { $changed = $true }
                $joined
            }
        } elseif ($line -eq 'scaletempo-stride=40') {
            $changed = $true
            "#scaletempo-stride=30"
        } elseif ($line -eq 'scaletempo-overlap=0.350000') {
            $changed = $true
            "#scaletempo-overlap=0.200000"
        } elseif ($line -eq 'scaletempo-search=16') {
            $changed = $true
            "#scaletempo-search=14"
        } else {
            $line
        }
    }
    if ($changed) {
        [System.IO.File]::WriteAllText($vlcrc, ($out -join "`r`n") + "`r`n")
        Write-Host "Restored VLC settings in $vlcrc" -ForegroundColor Green
        $removedAny = $true
    }
}

# 4. Remove system-wide DLL if installed into Program Files (requires Admin)
$vlcPlugins = "C:\Program Files\VideoLAN\VLC\plugins"
$dllDst = Join-Path $vlcPlugins "control\libsmart_speed_plugin.dll"
$cacheGen = "C:\Program Files\VideoLAN\VLC\vlc-cache-gen.exe"
if (Test-Path $dllDst) {
    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $isAdmin) {
        Write-Host "System-wide plugin found at $dllDst. Re-run PowerShell as Administrator to remove it." -ForegroundColor Yellow
        exit 1
    }
    Remove-Item $dllDst -Force
    if (Test-Path $cacheGen) {
        & $cacheGen $vlcPlugins
    }
    Write-Host "Removed $dllDst and refreshed VLC plugin cache." -ForegroundColor Green
    $removedAny = $true
}

# 5. Optionally remove saved config, feedback log, cached maps & subtitles
if ($RemoveData) {
    $vlcApp = Join-Path $env:APPDATA "vlc"
    foreach ($item in @("smart_speed.cfg", "smart_speed_feedback.jsonl", "smart_speed_segments")) {
        $p = Join-Path $vlcApp $item
        if (Test-Path $p) {
            Remove-Item $p -Recurse -Force
            Write-Host "Removed $p" -ForegroundColor Green
            $removedAny = $true
        }
    }
}

if (-not $removedAny) {
    Write-Host "Smart Speed for VLC does not appear to be installed." -ForegroundColor Cyan
} else {
    Write-Host "Uninstalled Smart Speed for VLC cleanly." -ForegroundColor Green
    if (-not $RemoveData) {
        Write-Host "Tip: pass -RemoveData to also delete saved config, feedback, and cached movie maps." -ForegroundColor DarkGray
    }
}
