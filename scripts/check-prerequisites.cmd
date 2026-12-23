@echo off
rem SPDX-License-Identifier: GPL-3.0-or-later
rem Read-only prerequisite check. Thin wrapper around
rem scripts\check-prerequisites.ps1; arguments pass through (e.g. -Json).
rem -ExecutionPolicy Bypass applies to this process only.
setlocal
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0check-prerequisites.ps1" %*
exit /b %ERRORLEVEL%
