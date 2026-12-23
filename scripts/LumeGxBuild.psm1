# SPDX-License-Identifier: GPL-3.0-or-later
# Shared prerequisite checks for the Windows build scripts.
#
# Read-only by design: nothing in this module downloads, installs, or
# modifies anything outside the current PowerShell process. The single
# exception is Import-VcVarsEnvironment, which copies the environment
# variables that Visual Studio's own vcvars64.bat sets into this process
# (the same thing a "Developer PowerShell" prompt does). It never writes
# to the registry, the user environment, or disk.
#
# Compatible with Windows PowerShell 5.1 and PowerShell 7.

Set-StrictMode -Version Latest

function Join-PathMany {
    # Join-Path only takes two segments in Windows PowerShell 5.1.
    param([Parameter(Mandatory = $true)][string[]]$Parts)
    $result = $Parts[0]
    for ($i = 1; $i -lt $Parts.Count; $i++) {
        $result = Join-Path $result $Parts[$i]
    }
    return $result
}

function New-CheckResult {
    param(
        [Parameter(Mandatory = $true)][string]$Name,
        [Parameter(Mandatory = $true)][ValidateSet('OK', 'WARN', 'MISSING')][string]$Status,
        [string]$Detail = '',
        [string]$Fix = '',
        [bool]$Required = $true
    )
    return [PSCustomObject][ordered]@{
        Name     = $Name
        Status   = $Status
        Required = $Required
        Detail   = $Detail
        Fix      = $Fix
    }
}

function Get-ToolPath {
    param([Parameter(Mandatory = $true)][string]$Name)
    $cmd = Get-Command $Name -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($null -eq $cmd) { return $null }
    if ($cmd.PSObject.Properties['Source'] -and $cmd.Source) { return $cmd.Source }
    if ($cmd.PSObject.Properties['Path'] -and $cmd.Path) { return $cmd.Path }
    return $null
}

function Invoke-Capture {
    # Run a native tool and capture combined output without letting its
    # stderr terminate the script (Windows PowerShell 5.1 + EAP=Stop trap).
    param(
        [Parameter(Mandatory = $true)][string]$Exe,
        [string[]]$Arguments = @()
    )
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $lines = @(& $Exe @Arguments 2>&1 | ForEach-Object { "$_" })
        $code = $LASTEXITCODE
        if ($null -eq $code) { $code = 0 }
        return [PSCustomObject]@{
            ExitCode = [int]$code
            Output   = ($lines -join "`n").Trim()
        }
    }
    catch {
        return [PSCustomObject]@{ ExitCode = -1; Output = "$($_.Exception.Message)" }
    }
    finally {
        $ErrorActionPreference = $previous
    }
}

function Get-PinnedToolchain {
    # Parse channel/targets out of rust-toolchain.toml without a TOML parser.
    param([Parameter(Mandatory = $true)][string]$RepoRoot)
    $file = Join-Path $RepoRoot 'rust-toolchain.toml'
    $result = [PSCustomObject]@{ Channel = $null; Targets = @(); File = $file }
    if (-not (Test-Path -LiteralPath $file)) { return $result }
    $text = Get-Content -LiteralPath $file -Raw
    if ($text -match '(?m)^\s*channel\s*=\s*"([^"]+)"') {
        $result.Channel = $Matches[1]
    }
    if ($text -match '(?m)^\s*targets\s*=\s*\[([^\]]*)\]') {
        $result.Targets = @([regex]::Matches($Matches[1], '"([^"]+)"') |
            ForEach-Object { $_.Groups[1].Value })
    }
    return $result
}

function Find-VisualStudio {
    # Locate a VS install with the x64 C++ tools. Prefers Microsoft's
    # vswhere.exe (shipped with the VS installer); falls back to scanning
    # the standard install roots. Executes nothing but vswhere itself.
    $candidates = @()

    $programFilesX86 = ${env:ProgramFiles(x86)}
    if ($programFilesX86) {
        $vswhere = Join-PathMany @($programFilesX86, 'Microsoft Visual Studio', 'Installer', 'vswhere.exe')
        if (Test-Path -LiteralPath $vswhere) {
            $r = Invoke-Capture $vswhere @(
                '-latest', '-products', '*',
                '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64',
                '-property', 'installationPath', '-format', 'value')
            if ($r.ExitCode -eq 0 -and $r.Output) {
                $candidates += ($r.Output -split "`n")[0].Trim()
            }
        }
    }

    foreach ($root in @($env:ProgramFiles, $programFilesX86)) {
        if (-not $root) { continue }
        foreach ($year in @('2022', '2019')) {
            foreach ($edition in @('BuildTools', 'Community', 'Professional', 'Enterprise')) {
                $candidates += Join-PathMany @($root, 'Microsoft Visual Studio', $year, $edition)
            }
        }
    }

    foreach ($candidate in $candidates) {
        if (-not $candidate) { continue }
        $vcvars = Join-PathMany @($candidate, 'VC', 'Auxiliary', 'Build', 'vcvars64.bat')
        if (Test-Path -LiteralPath $vcvars) {
            return [PSCustomObject]@{ Path = $candidate; VcVars64 = $vcvars }
        }
    }
    return $null
}

function Find-MsvcTool {
    # Newest MSVC toolset copy of a tool (cl.exe, ml64.exe, link.exe, ...)
    # inside a VS install, or $null.
    param(
        [Parameter(Mandatory = $true)][string]$VsPath,
        [Parameter(Mandatory = $true)][string]$Name
    )
    $toolsRoot = Join-PathMany @($VsPath, 'VC', 'Tools', 'MSVC')
    if (-not (Test-Path -LiteralPath $toolsRoot)) { return $null }
    $versions = @(Get-ChildItem -LiteralPath $toolsRoot -Directory -ErrorAction SilentlyContinue |
        Sort-Object -Descending -Property @{
            Expression = {
                try { [version]$_.Name } catch { [version]'0.0' }
            }
        })
    foreach ($version in $versions) {
        $tool = Join-PathMany @($version.FullName, 'bin', 'Hostx64', 'x64', $Name)
        if (Test-Path -LiteralPath $tool) { return $tool }
    }
    return $null
}

function Find-WindowsSdk {
    # Newest Windows 10/11 SDK that actually contains d3d12.h.
    $roots = @()
    if (${env:ProgramFiles(x86)}) {
        $roots += Join-PathMany @(${env:ProgramFiles(x86)}, 'Windows Kits', '10')
    }
    if ($env:ProgramFiles) {
        $roots += Join-PathMany @($env:ProgramFiles, 'Windows Kits', '10')
    }

    foreach ($root in $roots) {
        $includeRoot = Join-Path $root 'Include'
        if (-not (Test-Path -LiteralPath $includeRoot)) { continue }
        $versions = @(Get-ChildItem -LiteralPath $includeRoot -Directory -ErrorAction SilentlyContinue |
            Where-Object { $_.Name -match '^\d+\.\d+\.\d+\.\d+$' } |
            Sort-Object -Descending -Property @{ Expression = { [version]$_.Name } })
        foreach ($version in $versions) {
            $header = Join-PathMany @($version.FullName, 'um', 'd3d12.h')
            if (-not (Test-Path -LiteralPath $header)) { continue }
            $dxc = Join-PathMany @($root, 'bin', $version.Name, 'x64', 'dxc.exe')
            if (-not (Test-Path -LiteralPath $dxc)) {
                $dxc = Join-PathMany @($root, 'bin', 'x64', 'dxc.exe')
            }
            if (-not (Test-Path -LiteralPath $dxc)) { $dxc = $null }
            $lib = Join-PathMany @($root, 'Lib', $version.Name, 'um', 'x64', 'd3d12.lib')
            if (-not (Test-Path -LiteralPath $lib)) { $lib = $null }
            return [PSCustomObject]@{
                Root         = $root
                Version      = $version.Name
                IncludeDir   = $version.FullName
                D3D12Header  = $header
                D3D12Lib     = $lib
                Dxc          = $dxc
            }
        }
    }
    return $null
}

function Test-LumeGxPrerequisites {
    # Returns an array of check results. Pure inspection: no downloads,
    # no installs, no environment changes.
    param([Parameter(Mandatory = $true)][string]$RepoRoot)

    $results = @()
    $runningOnWindows = ($env:OS -eq 'Windows_NT')

    # --- Operating system / architecture ---------------------------------
    if (-not $runningOnWindows) {
        $results += New-CheckResult 'Windows x64' 'MISSING' `
            'This build targets Windows; the current OS is not Windows.' `
            'Run scripts\build-windows.cmd on Windows 10/11 x64.'
    }
    elseif (-not [Environment]::Is64BitOperatingSystem) {
        $results += New-CheckResult 'Windows x64' 'MISSING' `
            '32-bit Windows cannot build or run the x86_64-pc-windows-msvc target.' `
            'Use 64-bit Windows 10/11.'
    }
    else {
        $results += New-CheckResult 'Windows x64' 'OK' `
            ("{0}, {1}" -f [Environment]::OSVersion.VersionString, $env:PROCESSOR_ARCHITECTURE)
    }

    # --- Repository layout -------------------------------------------------
    $cargoToml = Join-Path $RepoRoot 'Cargo.toml'
    if (Test-Path -LiteralPath $cargoToml) {
        $results += New-CheckResult 'Repository root' 'OK' $RepoRoot
    }
    else {
        $results += New-CheckResult 'Repository root' 'MISSING' `
            "No Cargo.toml in $RepoRoot" `
            'Run the script from a checkout of the repository (scripts\ lives at its root).'
    }
    if (-not (Test-Path -LiteralPath (Join-Path $RepoRoot 'Cargo.lock'))) {
        $results += New-CheckResult 'Cargo.lock' 'MISSING' `
            'Cargo.lock not found; the build uses --locked and will fail without it.' `
            'Restore Cargo.lock from the repository.'
    }

    # --- Rust --------------------------------------------------------------
    $pinned = Get-PinnedToolchain $RepoRoot
    $rustc = Get-ToolPath 'rustc.exe'
    $cargo = Get-ToolPath 'cargo.exe'
    $rustup = Get-ToolPath 'rustup.exe'

    # Probing rustc/cargo through the rustup proxy from inside the repo
    # would silently download the pinned toolchain if it is missing.
    # So: ask rustup what is installed first, and only run rustc/cargo
    # when doing so cannot trigger a download.
    $pinnedInstalled = $null
    if ($pinned.Channel -and $rustup) {
        $list = Invoke-Capture $rustup @('toolchain', 'list')
        $pinnedInstalled = (@($list.Output -split "`n" | Where-Object {
            $_ -match ('^' + [regex]::Escape($pinned.Channel) + '(-|\s|$)')
        }).Count -gt 0)
    }
    $safeToProbeRust = (-not $pinned.Channel) -or (-not $rustup) -or $pinnedInstalled

    if ($rustc) {
        if ($safeToProbeRust) {
            $v = Invoke-Capture $rustc @('--version')
            $results += New-CheckResult 'rustc' 'OK' ("{0} ({1})" -f $v.Output, $rustc)
        }
        else {
            $results += New-CheckResult 'rustc' 'OK' `
                ("{0} (version not probed: pinned toolchain is missing and probing would download it)" -f $rustc)
        }
    }
    else {
        $results += New-CheckResult 'rustc' 'MISSING' 'rustc.exe not on PATH.' `
            'Install Rust via rustup (https://rustup.rs), then open a new terminal.'
    }
    if ($cargo) {
        if ($safeToProbeRust) {
            $v = Invoke-Capture $cargo @('--version')
            $results += New-CheckResult 'cargo' 'OK' ("{0} ({1})" -f $v.Output, $cargo)
        }
        else {
            $results += New-CheckResult 'cargo' 'OK' `
                ("{0} (version not probed: see rustc above)" -f $cargo)
        }
    }
    else {
        $results += New-CheckResult 'cargo' 'MISSING' 'cargo.exe not on PATH.' `
            'Install Rust via rustup (https://rustup.rs), then open a new terminal.'
    }

    if ($pinned.Channel) {
        $channel = $pinned.Channel
        if ($rustup) {
            if ($pinnedInstalled) {
                $results += New-CheckResult 'Pinned Rust toolchain' 'OK' `
                    ("{0} (rust-toolchain.toml)" -f $channel)
            }
            else {
                $results += New-CheckResult 'Pinned Rust toolchain' 'MISSING' `
                    ("rust-toolchain.toml pins {0}, which rustup has not installed. Cargo would download it silently; this script will not." -f $channel) `
                    ("Run: rustup toolchain install {0}  (or re-run the build with -AllowDownloads)" -f $channel)
            }

            $targetsOutput = ''
            if ($pinnedInstalled) {
                $targets = Invoke-Capture $rustup @(
                    'target', 'list', '--installed', '--toolchain', $channel)
                $targetsOutput = $targets.Output
            }
            if ($targetsOutput -match 'x86_64-pc-windows-msvc') {
                $results += New-CheckResult 'Rust target x86_64-pc-windows-msvc' 'OK' ''
            }
            else {
                $results += New-CheckResult 'Rust target x86_64-pc-windows-msvc' 'MISSING' `
                    'The MSVC target is not installed for the pinned toolchain.' `
                    ("Run: rustup target add --toolchain {0} x86_64-pc-windows-msvc (or re-run the build with -AllowDownloads)" -f $channel)
            }
        }
        else {
            $results += New-CheckResult 'Pinned Rust toolchain' 'WARN' `
                ("rustup not found, so the pinned {0} toolchain cannot be verified or fetched." -f $channel) `
                'Install Rust via rustup so rust-toolchain.toml is honoured.' $false
        }
    }

    if ($rustc -and $safeToProbeRust) {
        $vv = Invoke-Capture $rustc @('-vV')
        if ($vv.Output -match '(?m)^host:\s*(\S+)') {
            $hostTriple = $Matches[1]
            if ($hostTriple -eq 'x86_64-pc-windows-msvc') {
                $results += New-CheckResult 'Rust host triple' 'OK' $hostTriple
            }
            else {
                $results += New-CheckResult 'Rust host triple' 'MISSING' `
                    "rustc host is $hostTriple; this project needs x86_64-pc-windows-msvc (not -gnu)." `
                    'Install the MSVC toolchain: rustup toolchain install <channel>-x86_64-pc-windows-msvc'
            }
        }
    }

    # --- Visual Studio / MSVC ----------------------------------------------
    $vs = $null
    if ($runningOnWindows) { $vs = Find-VisualStudio }
    if ($vs) {
        $results += New-CheckResult 'Visual Studio C++ tools' 'OK' $vs.Path
    }
    else {
        $results += New-CheckResult 'Visual Studio C++ tools' 'MISSING' `
            'No Visual Studio / Build Tools install with the x64 C++ tools was found (vswhere + standard paths).' `
            'Install Visual Studio 2022 Build Tools with the "Desktop development with C++" workload (MSVC v143 x64/x86 build tools). This script never downloads it for you.'
    }

    foreach ($tool in @('cl.exe', 'ml64.exe', 'link.exe')) {
        $label = switch ($tool) {
            'cl.exe'   { 'MSVC compiler (cl.exe)' }
            'ml64.exe' { 'MSVC assembler (ml64.exe)' }
            'link.exe' { 'MSVC linker (link.exe)' }
        }
        $found = $null
        if ($vs) { $found = Find-MsvcTool $vs.Path $tool }
        $onPath = Get-ToolPath $tool
        if ($found) {
            $detail = $found
            if ($tool -eq 'link.exe' -and $onPath -and $onPath -notmatch 'Microsoft Visual Studio') {
                # Classic trap: Git for Windows ships an unrelated link.exe.
                $results += New-CheckResult $label 'WARN' `
                    ("PATH resolves link.exe to {0}, which is not the MSVC linker. The build script imports vcvars64 first, so it will use {1}." -f $onPath, $found) `
                    'If you build by hand, use a Developer PowerShell prompt.' $false
                continue
            }
            $results += New-CheckResult $label 'OK' $detail
        }
        elseif ($onPath) {
            $results += New-CheckResult $label 'WARN' `
                ("{0} found on PATH ({1}) but not inside a Visual Studio install." -f $tool, $onPath) `
                'Prefer the VS 2022 C++ Build Tools so cl/ml64/link versions match.' $false
        }
        else {
            $fix = 'Install the "Desktop development with C++" workload (MSVC v143 x64/x86 build tools).'
            if ($tool -eq 'ml64.exe') {
                $fix = 'ml64.exe ships with the MSVC x64 tools; add "MSVC v143 - VS 2022 C++ x64/x86 build tools" in the VS Installer.'
            }
            $results += New-CheckResult $label 'MISSING' "$tool not found." $fix
        }
    }

    # --- Windows SDK / D3D12 ------------------------------------------------
    $sdk = $null
    if ($runningOnWindows) { $sdk = Find-WindowsSdk }
    if ($sdk) {
        $results += New-CheckResult 'Windows SDK' 'OK' `
            ("{0} ({1})" -f $sdk.Version, $sdk.Root)
        $results += New-CheckResult 'd3d12.h' 'OK' $sdk.D3D12Header
        if ($sdk.D3D12Lib) {
            $results += New-CheckResult 'd3d12.lib (x64)' 'OK' $sdk.D3D12Lib
        }
        else {
            $results += New-CheckResult 'd3d12.lib (x64)' 'MISSING' `
                ("Headers for SDK {0} exist but Lib\{0}\um\x64\d3d12.lib does not." -f $sdk.Version) `
                'Repair/modify the Windows SDK in the VS Installer so the x64 libraries are installed.'
        }
        if ($sdk.Dxc) {
            $results += New-CheckResult 'dxc.exe (DirectX shader compiler)' 'OK' $sdk.Dxc
        }
        else {
            $dxcOnPath = Get-ToolPath 'dxc.exe'
            if ($dxcOnPath) {
                $results += New-CheckResult 'dxc.exe (DirectX shader compiler)' 'OK' $dxcOnPath
            }
            else {
                $results += New-CheckResult 'dxc.exe (DirectX shader compiler)' 'MISSING' `
                    'dxc.exe not found in the SDK bin folder or on PATH.' `
                    'Install/repair a Windows 10/11 SDK in the VS Installer (it provides dxc.exe).'
            }
        }
    }
    else {
        $results += New-CheckResult 'Windows SDK' 'MISSING' `
            'No Windows Kits\10 SDK with um\d3d12.h was found.' `
            'Install a Windows 11 SDK (or Windows 10 SDK) via the VS Installer individual components.'
        $results += New-CheckResult 'd3d12.h' 'MISSING' `
            'd3d12.h not found; the native D3D12 code cannot compile without it.' `
            'Install a Windows 10/11 SDK; the header lands in Windows Kits\10\Include\<version>\um\d3d12.h.'
        $results += New-CheckResult 'dxc.exe (DirectX shader compiler)' 'MISSING' `
            'dxc.exe not found.' `
            'Install a Windows 10/11 SDK; dxc.exe lands in Windows Kits\10\bin\<version>\x64.'
    }

    # --- Disk space (warning only) ------------------------------------------
    try {
        $driveRoot = [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($RepoRoot))
        $drive = New-Object IO.DriveInfo($driveRoot)
        $freeGb = [math]::Round($drive.AvailableFreeSpace / 1GB, 1)
        if ($freeGb -lt 10) {
            $results += New-CheckResult 'Free disk space' 'WARN' `
                ("{0} GB free on {1}; a release build's target folder can need more." -f $freeGb, $driveRoot) `
                'Free up space, or point CARGO_TARGET_DIR at a roomier drive.' $false
        }
        else {
            $results += New-CheckResult 'Free disk space' 'OK' `
                ("{0} GB free on {1}" -f $freeGb, $driveRoot) '' $false
        }
    }
    catch {
        # Non-fatal: some paths (UNC etc.) have no DriveInfo.
    }

    # --- git (optional) -------------------------------------------------------
    $git = Get-ToolPath 'git.exe'
    if ($git) {
        $results += New-CheckResult 'git (optional)' 'OK' $git '' $false
    }
    else {
        $results += New-CheckResult 'git (optional)' 'WARN' `
            'git not on PATH. Not needed to build, only to record the exact commit.' `
            '' $false
    }

    return $results
}

function Write-CheckResults {
    # Prints one line per check plus fixes. Returns the number of missing
    # required prerequisites.
    param([Parameter(Mandatory = $true)][object[]]$Results)

    $missingRequired = 0
    foreach ($r in $Results) {
        $tag = switch ($r.Status) {
            'OK'      { '[ OK ]' }
            'WARN'    { '[WARN]' }
            'MISSING' { '[MISS]' }
        }
        Write-Host ("{0} {1}" -f $tag, $r.Name)
        if ($r.Detail) { Write-Host ("       {0}" -f $r.Detail) }
        if ($r.Status -ne 'OK' -and $r.Fix) {
            Write-Host ("       Fix: {0}" -f $r.Fix)
        }
        if ($r.Status -eq 'MISSING' -and $r.Required) { $missingRequired++ }
    }
    Write-Host ''
    if ($missingRequired -eq 0) {
        Write-Host 'All required prerequisites are present.'
    }
    else {
        Write-Host ("{0} required prerequisite(s) missing - see Fix lines above." -f $missingRequired)
    }
    return $missingRequired
}

function Import-VcVarsEnvironment {
    # Run Visual Studio's own vcvars64.bat (from the located VS install,
    # never from the repo or the network) and copy the environment it sets
    # into this process, so cl/ml64/link and the SDK INCLUDE/LIB paths are
    # exactly what a Developer PowerShell prompt would provide.
    param([Parameter(Mandatory = $true)][string]$VcVars64)

    if (-not (Test-Path -LiteralPath $VcVars64)) {
        throw "vcvars64.bat not found: $VcVars64"
    }
    $cmdExe = Join-Path $env:SystemRoot 'System32\cmd.exe'
    $previous = $ErrorActionPreference
    $ErrorActionPreference = 'Continue'
    try {
        $lines = @(& $cmdExe /d /c "`"$VcVars64`" >nul 2>&1 && set" |
            ForEach-Object { "$_" })
        if ($LASTEXITCODE -ne 0) {
            throw "vcvars64.bat failed with exit code $LASTEXITCODE"
        }
    }
    finally {
        $ErrorActionPreference = $previous
    }
    $count = 0
    foreach ($line in $lines) {
        if ($line -match '^([^=]+)=(.*)$') {
            [Environment]::SetEnvironmentVariable($Matches[1], $Matches[2], 'Process')
            $count++
        }
    }
    if ($count -eq 0) { throw 'vcvars64.bat produced no environment variables.' }
    return $count
}

Export-ModuleMember -Function @(
    'Join-PathMany',
    'Get-ToolPath',
    'Invoke-Capture',
    'Get-PinnedToolchain',
    'Find-VisualStudio',
    'Find-MsvcTool',
    'Find-WindowsSdk',
    'Test-LumeGxPrerequisites',
    'Write-CheckResults',
    'Import-VcVarsEnvironment'
)
