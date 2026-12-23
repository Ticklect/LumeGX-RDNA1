# Building on Windows

One command, from the repository root:

```powershell
.\build-windows.cmd
```

That checks every prerequisite first, imports the Visual Studio build
environment into its own process, and runs
`cargo build --locked --release -p larp`, producing
`target\release\larp.exe` and the replacement shaders in
`target\shader-replace`. If anything required is missing it stops before
building and prints the exact fix for each item.

Just want the check, without building?

```powershell
.\scripts\check-prerequisites.cmd          # or the .ps1 directly
.\scripts\check-prerequisites.ps1 -Json    # machine-readable, for CI
.\build-windows.cmd -CheckOnly             # same check via the build script
```

Exit code `0` means every required prerequisite is present (or the build
succeeded); `1` means something required is missing; see
[Exit codes](#exit-codes).

## Prerequisites

| Requirement | Why | How to get it |
|---|---|---|
| Windows 10/11 x64 | The target is `x86_64-pc-windows-msvc` | — |
| Rust via [rustup](https://rustup.rs) | `rust-toolchain.toml` pins the exact channel (currently `1.98.1`) and the MSVC target; rustup honours the pin | Install rustup, open a new terminal |
| Visual Studio 2022 Build Tools, "Desktop development with C++" workload | Provides `cl.exe` (C++ compiler), `ml64.exe` (x64 assembler), `link.exe` (MSVC linker) | VS Installer → Build Tools → workload above; make sure "MSVC v143 – VS 2022 C++ x64/x86 build tools" is ticked |
| Windows 11 SDK (or Windows 10 SDK) | Provides `d3d12.h`, `d3d12.lib`, and `dxc.exe` (DirectX shader compiler) | VS Installer → Individual components → a Windows SDK |

The check verifies each of these by name — including that `d3d12.h`
actually exists under `Windows Kits\10\Include\<version>\um\`, that the
matching x64 `d3d12.lib` is present, and that `ml64.exe` is inside the
Visual Studio install (it is easy to have the compiler but not the x64
assembler). It also warns if `link.exe` on your `PATH` is not Microsoft's
— Git for Windows ships an unrelated `link.exe`, which is a classic cause
of baffling link errors when building by hand outside a Developer prompt.
The build script imports `vcvars64.bat` from your Visual Studio install
first, so it always uses the MSVC linker regardless.

## Downloads and consent

The scripts **never** download or install Visual Studio, the Windows SDK,
or Rust itself. Two things can involve the network, and both need your
consent first:

1. **rustup** fetching the pinned toolchain / `x86_64-pc-windows-msvc`
   target, if they are not installed yet. Plain `cargo build` would fetch
   these silently because of `rust-toolchain.toml`; this script checks
   first and asks.
2. **cargo** fetching crates from crates.io that are not already in your
   local cargo cache.

Interactively, you are asked once, with both items listed. To consent up
front (CI, scripts), pass `-AllowDownloads` (or `-Yes`). To forbid
downloads entirely, pass `-Offline`: cargo gets `--offline`, and a
missing pinned toolchain is a hard error with the one-time install
command printed. In a non-interactive shell with neither flag, the script
stops with exit code `4` rather than downloading silently or hanging on
an invisible prompt.

The only code the build script runs besides cargo/rustup is Visual
Studio's own `vcvars64.bat` from your installed copy (located via
Microsoft's `vswhere.exe`, falling back to the standard install paths),
to set `PATH`/`INCLUDE`/`LIB` for the build process — the same thing a
"Developer PowerShell" prompt does. Nothing is written to the registry
or your user environment, and no code is fetched or executed from the
network or from the repository beyond the build itself.

## Options

```powershell
.\build-windows.cmd -Profile Diag        # target\diag, diagnostics feature
.\build-windows.cmd -Profile Debug       # target\debug
.\build-windows.cmd -Offline             # no network at all
.\build-windows.cmd -AllowDownloads      # consent to rustup/cargo downloads
.\build-windows.cmd -Jobs 8              # cargo --jobs 8 (default: cargo decides)
.\build-windows.cmd -Package larp        # package to build (default larp)
.\build-windows.cmd -LogFile build.log   # also write a transcript
.\scripts\build-windows.ps1 -ExtraCargoArgs '--features','tracy'
```

PowerShell users can call `scripts\build-windows.ps1` directly; the
`.cmd` wrapper exists so the build also works from `cmd.exe` and by
double-clicking, and so execution policy never blocks it (the wrapper
passes `-ExecutionPolicy Bypass` for that one process only — it does not
change your machine or user policy). Both scripts work in Windows
PowerShell 5.1 and PowerShell 7.

On success the script prints the executable path, size, and SHA256, so a
build can be identified exactly in a bug report or an A/B comparison.

## After the build

For the fixes of FSR 3.1 frame generation round the player's car, run
`tools\fetch-ffx.ps1` once before the build (it downloads 13 files of AMD's
FidelityFX SDK; the build scripts do not run it). Without them the build
warns and leaves those fixes out. The launcher is built with
`-Package larp-launcher`.

The Agility SDK and FSR runtime DLLs are **not** downloaded by the build.
As in the README's "Running on an RX 5700 XT" section, put
`D3D12Core.dll` + `d3d12SDKLayers.dll` in `target\release\D3D12\` and
AMD's `amd_fidelityfx_*_dx12.dll` in `target\release\fsr\`, then start
with `.\play-rx5700xt.cmd "<path to game_scarlett_master.exe>"`.

## Troubleshooting

- **`[MISS] MSVC assembler (ml64.exe)`** — the C++ workload is installed
  without the x64 tools. VS Installer → Modify → tick
  "MSVC v143 – VS 2022 C++ x64/x86 build tools".
- **`[MISS] d3d12.h` / `dxc.exe`** — no Windows SDK, or an SDK without
  the headers/tools. VS Installer → Individual components → install a
  Windows 11 SDK (or repair the existing one).
- **`[MISS] Pinned Rust toolchain`** — run the printed
  `rustup toolchain install …` once, or build with `-AllowDownloads`.
- **Rust host triple is `…-pc-windows-gnu`** — you have the GNU toolchain;
  this project needs MSVC. Install the pinned channel with the
  `-x86_64-pc-windows-msvc` suffix and make it the default, or let
  `rust-toolchain.toml` select it via rustup.
- **Link errors mentioning an unexpected `link.exe`** — see the Git for
  Windows note above; build via `build-windows.cmd` or a Developer
  PowerShell prompt.
- **Very slow first build / antivirus scanning `target\`** — the first
  release build compiles the whole workspace. Excluding the checkout's
  `target` folder from real-time scanning is a common local speedup; that
  is your call to make in Windows Security, the script does not touch it.
- **Low disk space warning** — a release `target` folder is large. Free
  space, or set `CARGO_TARGET_DIR` to a roomier drive (the script
  honours it when verifying the output).

## Exit codes

| Code | Meaning |
|---|---|
| `0` | Check passed, or build succeeded and the `.exe` was verified |
| `1` | A required prerequisite is missing (fixes printed), or cargo succeeded but the expected `.exe` was not found |
| `2` | Usage error: not Windows, not a repository checkout, invalid arguments |
| `4` | Download consent declined, or unavailable in a non-interactive shell |
| other | Cargo's (or rustup's) own exit code when the build/fetch itself failed |
