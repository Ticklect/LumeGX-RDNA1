# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
    Check (only) whether this machine can build LumeGX on Windows.

.DESCRIPTION
    Read-only prerequisite check: Windows x64, rustc/cargo/rustup and the
    toolchain pinned in rust-toolchain.toml, the x86_64-pc-windows-msvc
    target, Visual Studio C++ tools (cl.exe, ml64.exe, link.exe), and a
    Windows SDK providing d3d12.h, d3d12.lib and dxc.exe.

    Downloads nothing, installs nothing, changes nothing. Every missing
    item is printed with the exact fix. Exit code 0 means every required
    prerequisite is present; 1 means at least one is missing.

.EXAMPLE
    .\scripts\check-prerequisites.ps1

.EXAMPLE
    .\scripts\check-prerequisites.ps1 -Json
    Machine-readable output for CI or other tooling.
#>
[CmdletBinding()]
param(
    # Repository root. Defaults to the parent of this script's folder.
    [string]$RepoRoot,
    # Emit JSON instead of the human-readable table.
    [switch]$Json
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

if (-not $RepoRoot) {
    if (-not $PSScriptRoot) {
        Write-Host 'Cannot determine the script folder; pass -RepoRoot <path to checkout>.'
        exit 2
    }
    $RepoRoot = Split-Path -Parent $PSScriptRoot
}

Import-Module (Join-Path $PSScriptRoot 'LumeGxBuild.psm1') -Force

$results = @(Test-LumeGxPrerequisites -RepoRoot $RepoRoot)
$missing = @($results | Where-Object { $_.Status -eq 'MISSING' -and $_.Required }).Count

if ($Json) {
    [PSCustomObject][ordered]@{
        repoRoot        = $RepoRoot
        ok              = ($missing -eq 0)
        missingRequired = $missing
        checks          = $results
    } | ConvertTo-Json -Depth 4
}
else {
    Write-Host "LumeGX Windows build prerequisites"
    Write-Host "Repository: $RepoRoot"
    Write-Host ''
    [void](Write-CheckResults -Results $results)
    if ($missing -eq 0) {
        Write-Host 'Next step: .\build-windows.cmd   (or .\scripts\build-windows.ps1)'
    }
}

if ($missing -eq 0) { exit 0 } else { exit 1 }
