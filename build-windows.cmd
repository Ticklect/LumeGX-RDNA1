@echo off
rem SPDX-License-Identifier: GPL-3.0-or-later
rem One-command Windows build. Thin wrapper around scripts\build-windows.ps1;
rem all arguments are passed through, e.g.:
rem   build-windows.cmd -CheckOnly
rem   build-windows.cmd -Offline
rem   build-windows.cmd -Profile Diag -AllowDownloads
rem -ExecutionPolicy Bypass applies to this process only; it does not change
rem the machine or user execution policy.
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\build-windows.ps1" %*
exit /b %ERRORLEVEL%
