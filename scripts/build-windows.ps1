# SPDX-License-Identifier: GPL-3.0-or-later
<#
.SYNOPSIS
    One-command Windows build for LumeGX (default: release build of larp).

.DESCRIPTION
    1. Checks every prerequisite first (rustc/cargo, the toolchain pinned
       in rust-toolchain.toml, Visual Studio C++ tools incl. ml64.exe,
       Windows SDK d3d12.h / d3d12.lib / dxc.exe) and stops with a clear
       fix-it list if anything required is missing.
    2. Imports the Visual Studio vcvars64 environment into this process
       only, so cl/ml64/link and the SDK paths match a Developer
       PowerShell prompt. Nothing is written to the registry or disk.
    3. Runs: cargo build --locked --release -p larp
       producing target\release\larp.exe (and target\shader-replace).

    Downloads: this script never downloads Visual Studio, the Windows SDK,
    or anything else on its own. Two things can involve the network, and
    both need your consent first:
      * rustup fetching the pinned toolchain / MSVC target, if missing;
      * cargo fetching crates from crates.io, unless -Offline is given.
    Consent is asked interactively, or granted up front with
    -AllowDownloads (alias -Yes). In a non-interactive shell without
    -AllowDownloads or -Offline the script stops and says so, rather
    than downloading silently or hanging on a prompt nobody can see.

    Exit codes: 0 success; 1 a required prerequisite is missing;
    2 usage error (not Windows, not a checkout, bad arguments);
    4 download consent declined or unavailable non-interactively;
    otherwise cargo's own exit code when the build itself fails.

.EXAMPLE
    .\build-windows.cmd
    The one command. Prompts before any download.

.EXAMPLE
    .\scripts\build-windows.ps1 -CheckOnly
    Prerequisites only; builds nothing, downloads nothing.

.EXAMPLE
    .\scripts\build-windows.ps1 -Offline
    Build with cargo --offline (warm crate cache, pinned toolchain
    already installed). No network use at all.

.EXAMPLE
    .\scripts\build-windows.ps1 -Profile Diag -AllowDownloads
    Diagnostics profile: cargo build --profile diag -p larp
    --features diagnostics, output in target\diag.
#>
[CmdletBinding()]
param(
    # Release (default), Diag (release + diagnostics feature), or Debug.
    [ValidateSet('Release', 'Diag', 'Debug')]
    [string]$Profile = 'Release',

    # Cargo package to build. The game binary is 'larp'.
    [string]$Package = 'larp',

    # Check prerequisites and stop. No build, no downloads, no prompts.
    [switch]$CheckOnly,

    # Pass --offline to cargo and refuse any rustup download.
    [switch]$Offline,

    # Consent up front to rustup/cargo downloads (see .DESCRIPTION).
    [switch]$AllowDownloads,

    # Alias-style consent switch, same meaning as -AllowDownloads.
    [switch]$Yes,

    # Parallel cargo jobs. 0 (default) lets cargo decide.
    [ValidateRange(0, 256)]
    [int]$Jobs = 0,

    # Extra arguments appended to the cargo command line, e.g.
    # -ExtraCargoArgs '--features','tracy'
    [string[]]$ExtraCargoArgs = @(),

    # Repository root. Defaults to the parent of this script's folder.
    [string]$RepoRoot,

    # Also write a transcript of this run to the given file.
    [string]$LogFile
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Test-Interactive {
    try {
        return ([Environment]::UserInteractive -and
                -not [Console]::IsInputRedirected)
    }
    catch {
        return $false
    }
}

function Confirm-Downloads {
    param([string[]]$Reasons)
    Write-Host ''
    Write-Host 'This build may download the following:'
    foreach ($reason in $Reasons) { Write-Host "  - $reason" }
    Write-Host 'Nothing else is downloaded. Visual Studio and the Windows SDK are never fetched by this script.'
    if (-not (Test-Interactive)) {
        Write-Host ''
        Write-Host 'Non-interactive shell: not downloading without consent.'
        Write-Host 'Re-run with -AllowDownloads to consent, or -Offline to forbid downloads.'
        return $false
    }
    $answer = Read-Host 'Proceed? [y/N]'
    return ($answer -match '^(y|yes)$')
}

$transcriptStarted = $false
try {
    if ($LogFile) {
        Start-Transcript -Path $LogFile -Force | Out-Null
        $transcriptStarted = $true
    }

    if ($env:OS -ne 'Windows_NT') {
        Write-Host 'This script builds on Windows 10/11 x64 only.'
        Write-Host 'On other systems use scripts\check-prerequisites.ps1 for the requirements list,'
        Write-Host 'or build in a Windows VM / on the target machine.'
        exit 2
    }
    if ($Package -notmatch '^[A-Za-z0-9][A-Za-z0-9_-]*$') {
        Write-Host "Invalid -Package value: $Package"
        exit 2
    }
    if (-not $RepoRoot) {
        if (-not $PSScriptRoot) {
            Write-Host 'Cannot determine the script folder; pass -RepoRoot <path to checkout>.'
            exit 2
        }
        $RepoRoot = Split-Path -Parent $PSScriptRoot
    }
    $RepoRoot = [IO.Path]::GetFullPath($RepoRoot)

    Import-Module (Join-Path $PSScriptRoot 'LumeGxBuild.psm1') -Force

    Write-Host "LumeGX Windows build ($Profile, package $Package)"
    Write-Host "Repository: $RepoRoot"
    Write-Host ''
    $results = @(Test-LumeGxPrerequisites -RepoRoot $RepoRoot)
    [void](Write-CheckResults -Results $results)

    $missingRequired = @($results | Where-Object {
        $_.Status -eq 'MISSING' -and $_.Required
    })
    # The only missing items this script may fix itself (with consent) are
    # the rustup-managed toolchain and target. Everything else is a hard
    # stop with the Fix lines already printed above.
    $rustupFixable = @($missingRequired | Where-Object {
        $_.Name -eq 'Pinned Rust toolchain' -or
        $_.Name -eq 'Rust target x86_64-pc-windows-msvc'
    })
    $hardMissing = @($missingRequired | Where-Object {
        $_.Name -ne 'Pinned Rust toolchain' -and
        $_.Name -ne 'Rust target x86_64-pc-windows-msvc'
    })

    if ($CheckOnly) {
        if ($missingRequired.Count -eq 0) { exit 0 } else { exit 1 }
    }
    if ($hardMissing.Count -gt 0) {
        Write-Host ''
        Write-Host 'Build not started: install the missing prerequisite(s) above, then re-run.'
        Write-Host 'This script does not download Visual Studio, the Windows SDK, or Rust itself.'
        exit 1
    }

    # --- Download consent --------------------------------------------------
    $consent = ($AllowDownloads -or $Yes)
    $reasons = @()
    if ($rustupFixable.Count -gt 0) {
        if ($Offline) {
            Write-Host ''
            Write-Host 'The pinned Rust toolchain/target is missing and -Offline forbids fetching it.'
            Write-Host 'Install it once (see Fix lines above), then re-run with -Offline.'
            exit 1
        }
        $reasons += 'the pinned Rust toolchain / x86_64-pc-windows-msvc target, via rustup'
    }
    if (-not $Offline) {
        $reasons += 'crates from crates.io, via cargo (only those not already in the local cargo cache)'
    }
    if ($reasons.Count -gt 0 -and -not $consent) {
        if (-not (Confirm-Downloads $reasons)) {
            Write-Host 'Stopped before any download. Nothing was changed.'
            exit 4
        }
        $consent = $true
    }

    # --- Fetch pinned toolchain/target, explicitly, only with consent -----
    if ($rustupFixable.Count -gt 0) {
        $pinned = Get-PinnedToolchain $RepoRoot
        $rustup = Get-ToolPath 'rustup.exe'
        if (-not $pinned.Channel -or -not $rustup) {
            Write-Host 'Cannot fetch the pinned toolchain: rustup or the pinned channel is missing.'
            exit 1
        }
        $channel = $pinned.Channel
        $names = @($rustupFixable | ForEach-Object { $_.Name })
        if ($names -contains 'Pinned Rust toolchain') {
            Write-Host ''
            Write-Host "Running: rustup toolchain install $channel"
            & $rustup toolchain install $channel
            if ($LASTEXITCODE -ne 0) {
                Write-Host "rustup toolchain install failed (exit $LASTEXITCODE)."
                exit $LASTEXITCODE
            }
        }
        if ($names -contains 'Rust target x86_64-pc-windows-msvc') {
            Write-Host ''
            Write-Host "Running: rustup target add --toolchain $channel x86_64-pc-windows-msvc"
            & $rustup target add --toolchain $channel x86_64-pc-windows-msvc
            if ($LASTEXITCODE -ne 0) {
                Write-Host "rustup target add failed (exit $LASTEXITCODE)."
                exit $LASTEXITCODE
            }
        }
    }

    # --- Visual Studio environment (this process only) ----------------------
    $vs = Find-VisualStudio
    if (-not $vs) {
        Write-Host 'Visual Studio C++ tools disappeared between check and build; re-run the check.'
        exit 1
    }
    [void](Import-VcVarsEnvironment $vs.VcVars64)
    Write-Host ''
    Write-Host "Imported vcvars64 environment from $($vs.Path)"

    # vcvars puts the SDK tools on PATH; if dxc.exe is still not visible,
    # prepend the SDK bin folder found by the check (process PATH only).
    if (-not (Get-ToolPath 'dxc.exe')) {
        $sdk = Find-WindowsSdk
        if ($sdk -and $sdk.Dxc) {
            $env:PATH = (Split-Path -Parent $sdk.Dxc) + ';' + $env:PATH
            Write-Host "Added SDK tool folder to PATH for this build: $(Split-Path -Parent $sdk.Dxc)"
        }
    }
    foreach ($tool in @('cl.exe', 'ml64.exe', 'link.exe', 'dxc.exe')) {
        if (-not (Get-ToolPath $tool)) {
            Write-Host "$tool is still not on PATH after importing vcvars64."
            Write-Host 'Open the VS Installer and confirm the C++ x64 tools and a Windows SDK are installed.'
            exit 1
        }
    }

    # --- Build ---------------------------------------------------------------
    $cargo = Get-ToolPath 'cargo.exe'
    $cargoArgs = @('build', '--locked', '-p', $Package)
    switch ($Profile) {
        'Release' { $cargoArgs += '--release' }
        'Diag' {
            $cargoArgs += @('--profile', 'diag')
            if ($Package -eq 'larp') { $cargoArgs += @('--features', 'diagnostics') }
        }
        'Debug' { }
    }
    if ($Offline) { $cargoArgs += '--offline' }
    if ($Jobs -gt 0) { $cargoArgs += @('--jobs', "$Jobs") }
    if ($ExtraCargoArgs.Count -gt 0) { $cargoArgs += $ExtraCargoArgs }

    Write-Host ''
    Write-Host ("Running: cargo {0}" -f ($cargoArgs -join ' '))
    Write-Host '(First build compiles the whole workspace; this can take a while.)'
    Push-Location $RepoRoot
    try {
        & $cargo @cargoArgs
        $buildExit = $LASTEXITCODE
    }
    finally {
        Pop-Location
    }
    if ($buildExit -ne 0) {
        Write-Host ''
        Write-Host "cargo build failed (exit $buildExit). The first error above is the one that matters;"
        Write-Host 're-run scripts\check-prerequisites.ps1 if it mentions a missing tool, header, or library.'
        exit $buildExit
    }

    # --- Verify output --------------------------------------------------------
    $profileDir = switch ($Profile) {
        'Release' { 'release' }
        'Diag'    { 'diag' }
        'Debug'   { 'debug' }
    }
    $targetDir = $env:CARGO_TARGET_DIR
    if (-not $targetDir) { $targetDir = Join-Path $RepoRoot 'target' }
    $exe = Join-PathMany @($targetDir, $profileDir, "$Package.exe")
    if (-not (Test-Path -LiteralPath $exe)) {
        Write-Host ''
        Write-Host "cargo reported success but $exe does not exist."
        Write-Host 'If CARGO_TARGET_DIR or .cargo\config.toml redirects output, look there instead.'
        exit 1
    }
    $exeItem = Get-Item -LiteralPath $exe
    $hash = (Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash
    Write-Host ''
    Write-Host 'Build succeeded.'
    Write-Host ("  {0}" -f $exe)
    Write-Host ("  {0:N1} MB, SHA256 {1}" -f ($exeItem.Length / 1MB), $hash)

    if ($Package -eq 'larp') {
        $shaderDir = Join-Path $targetDir 'shader-replace'
        if (Test-Path -LiteralPath $shaderDir) {
            Write-Host "  Replacement shaders: $shaderDir"
        }
        else {
            Write-Host "  WARNING: $shaderDir not found; the build normally compiles replacement shaders there."
        }
        Write-Host ''
        Write-Host 'Runtime files this script does NOT download (see README, "Running on an RX 5700 XT"):'
        Write-Host ("  - Agility SDK D3D12Core.dll + d3d12SDKLayers.dll into {0}\D3D12\" -f (Join-Path $targetDir $profileDir))
        Write-Host ("  - AMD FSR amd_fidelityfx_*_dx12.dll into {0}\fsr\" -f (Join-Path $targetDir $profileDir))
        Write-Host 'Then start with .\play-rx5700xt.cmd "<path to game_scarlett_master.exe>".'
    }
    exit 0
}
finally {
    if ($transcriptStarted) {
        try { Stop-Transcript | Out-Null } catch { }
    }
}
