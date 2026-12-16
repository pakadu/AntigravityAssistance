@echo off
title AntigravityCaller Installer
if exist "%~dp0app\install.ps1" (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0app\install.ps1"
) else (
    powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0install.ps1"
)
