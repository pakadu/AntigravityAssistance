param(
    [switch]$Clean
)

$ErrorActionPreference = "Stop"

$TargetDir = "C:\Tools\AntigravityCaller"
$LegacyDir = "C:\Tools\DualVoiceAssistant"
$SourceDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$StartupDir = [Environment]::GetFolderPath("Startup")
$StartupLink = Join-Path $StartupDir "AntigravityCaller.lnk"
$LegacyStartupLink = Join-Path $StartupDir "DualVoiceAssistant.lnk"

function Clear-MarkOfTheWeb([string]$PathToUnblock) {
    if (Test-Path $PathToUnblock) {
        Get-ChildItem -Path $PathToUnblock -Recurse -File -ErrorAction SilentlyContinue | ForEach-Object {
            Unblock-File -Path $_.FullName -ErrorAction SilentlyContinue
            Remove-Item -Path $_.FullName -Stream "Zone.Identifier" -ErrorAction SilentlyContinue
        }
    }
}

function Find-SourceFile([string[]]$Candidates) {
    foreach ($candidate in $Candidates) {
        if (Test-Path $candidate) {
            return $candidate
        }
    }
    return $null
}

Clear-MarkOfTheWeb $SourceDir

Get-Process -Name "AntigravityCaller", "DualVoiceAssistant" -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 600

if (Test-Path $LegacyStartupLink) {
    Remove-Item -Force $LegacyStartupLink -ErrorAction SilentlyContinue
}

if ($Clean) {
    if (Test-Path $StartupLink) {
        Remove-Item -Force $StartupLink -ErrorAction SilentlyContinue
    }
    if (Test-Path $TargetDir) {
        Remove-Item -Recurse -Force $TargetDir -ErrorAction Stop
    }
}

$SrcExe = Find-SourceFile @(
    (Join-Path $SourceDir "AntigravityCaller.exe"),
    (Join-Path $SourceDir "target\release\AntigravityCaller.exe"),
    (Join-Path $SourceDir "target\x86_64-pc-windows-gnu\release\AntigravityCaller.exe")
)
if (-not $SrcExe) {
    Write-Host "[ERROR] AntigravityCaller.exe not found." -ForegroundColor Red
    Write-Host "Download the prebuilt release ZIP or run 'cargo build --release' first." -ForegroundColor Yellow
    Read-Host "Press Enter to exit"
    exit 1
}

$SrcIni = Find-SourceFile @(
    (Join-Path $SourceDir "config.ini"),
    (Join-Path (Split-Path -Parent $SourceDir) "config.ini")
)

New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null

# Migrate existing calibrated wake-word model from legacy DualVoiceAssistant install if present
$ModelPath = Join-Path $TargetDir "hey_antigravity.rpw"
$LegacyModel = Join-Path $LegacyDir "hey_antigravity.rpw"
if ((-not $Clean) -and (-not (Test-Path $ModelPath)) -and (Test-Path $LegacyModel)) {
    Copy-Item -Force $LegacyModel $ModelPath
}

Copy-Item -Force $SrcExe (Join-Path $TargetDir "AntigravityCaller.exe")

$TargetIni = Join-Path $TargetDir "config.ini"
if ($SrcIni -and ($Clean -or (-not (Test-Path $TargetIni)))) {
    Copy-Item -Force $SrcIni $TargetIni
} elseif (Test-Path $TargetIni) {
    $iniText = Get-Content -Raw $TargetIni -ErrorAction SilentlyContinue
    if ($iniText -notmatch "(?im)^\s*SoundVolume\s*=") {
        Add-Content -Path $TargetIni -Value "SoundVolume=0.35"
    }
}

Clear-MarkOfTheWeb $TargetDir

$ExePath = Join-Path $TargetDir "AntigravityCaller.exe"
Start-Process -FilePath $ExePath -ArgumentList "--install-startup" -WorkingDirectory $TargetDir -Wait

if (-not (Test-Path $ModelPath)) {
    Write-Host "Starting voice enrollment (speak 'Hey Antigravity' 5 times)..."
    $proc = Start-Process -FilePath $ExePath -ArgumentList "--enroll", "--no-relaunch" -WorkingDirectory $TargetDir -Wait -PassThru
    if (-not (Test-Path $ModelPath)) {
        Write-Host ""
        Write-Host "[ERROR] hey_antigravity.rpw was not created (exit code: $($proc.ExitCode))." -ForegroundColor Red
        Read-Host "Press Enter to exit"
        exit 1
    }
}

Write-Host "Launching AntigravityCaller tray daemon from $ExePath..."
Start-Process -FilePath $ExePath -WorkingDirectory $TargetDir
Start-Sleep -Milliseconds 1000

$running = Get-Process -Name "AntigravityCaller" -ErrorAction SilentlyContinue
if ($running) {
    Write-Host "SUCCESS: AntigravityCaller is running in the system tray (PID: $($running[0].Id))." -ForegroundColor Green
} else {
    Write-Host "[WARNING] AntigravityCaller did not stay running. Check $TargetDir\antigravity_caller.log." -ForegroundColor Yellow
}
Start-Sleep -Seconds 2
