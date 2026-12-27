param(
    [Parameter(ValueFromRemainingArguments = $true)]
    [string[]]$VlcArgs
)

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$distDir = Join-Path $scriptDir "dist"
$env:VLC_PLUGIN_PATH = $distDir

$vlcExe = "C:\Program Files\VideoLAN\VLC\vlc.exe"
$argsList = @("--extraintf", "smart_speed")
if ($VlcArgs) {
    $argsList += $VlcArgs
}

Write-Host "Launching VLC 3.0 with Smart Speed plugin..." -ForegroundColor Cyan
Start-Process -FilePath $vlcExe -ArgumentList $argsList
