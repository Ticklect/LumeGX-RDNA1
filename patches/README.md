# FidelityFX frame-interpolation patches

`crates/larp-gpu/build.rs` compiles the passes `src/fgcar/swap.rs` puts in
place of AMD's from thirteen files of the
[FidelityFX SDK](https://github.com/GPUOpen-LibrariesAndSDKs/FidelityFX-SDK)
v2.4.0 (commit `7539ae8b6568ad29ed78a753404351daf3b5cca7`), with the
`fsr3-*.patch` files here applied in the order of `PATCHES` in `build.rs`.
The SDK's files are MIT-licensed by AMD (the notice is in `NOTICE`); none of
them is in this repository. The patches are from
[larpcity/larp](https://github.com/larpcity/larp) (c0ldpiston;
GPL-3.0-or-later).

`fsr3-car-low-fps.patch` puts every change it makes under `LARP_LOW_FPS`, which
`build.rs` defines only for the `*-low-fps.dxil` permutations
(`LARP_FG_CAR_LOW_FPS`, off unless set): the other passes compile as the
patches before it leave them.

## Where the files come from

The build never downloads anything. Give it the files once, either way:

- Run the fetch script (it needs network):

  ```powershell
  powershell -ExecutionPolicy Bypass -File tools\fetch-ffx.ps1
  ```

  It fetches the files from `raw.githubusercontent.com` at that commit,
  checks each against the SHA-256 beside it in `FILES` in `build.rs`, and
  keeps them, CRLF as the patches expect, in `target/ffx-fg-v2.4.0/stock/`.
- Set `LARP_FFX_DIR` to a folder with the SDK's layout: a checkout of the SDK
  at that commit, or one `tools\fetch-ffx.ps1 -Dest <folder>` filled, to
  copy to a builder without network. The build then reads the files from there instead of
  `stock/`.

Without either, the build still succeeds, with a cargo warning naming the
fetch script: larp.exe is built without the FSR 3.1 frame generation fixes,
and logs them as not in this build. Fetch the files and build again to get
them. Every build that has the files checks them against the blake3 in
`FILES` and writes the patched copies to `target/ffx-fg-v2.4.0/patched/`,
which dxc compiles. These stop the build: `LARP_FFX_DIR` without every file,
`stock/` with only some of them (a fetch that stopped part way), a file that
does not match its hash, a patch that does not apply. If a file in `stock/`
is missing or does not match, run the script again.

The hashes are of the files as the SDK's repository has them (LF line
endings). To check them by hand, download one from the URL above and run
`b3sum <file>`, or compare `sha256sum <file>` (`Get-FileHash <file>` in
PowerShell) with the SHA-256 in the comment beside it in `FILES`. Files in
`stock/` are CRLF, so their hashes differ; the build reads LF or CRLF.

**For a release build**: run the fetch script (or set `LARP_FFX_DIR`) before
`cargo build --release -p larp`, and look for the warning "FSR 3.1 frame
generation fixes left out" in the build's output. If it is there, the build
has no fixes. `cargo clean` removes the files with the rest of `target`.

## Changing a patch

A patch is the difference from the files as the patches before it in
`PATCHES` leave them, not from `stock/`: `fsr3-car-shadow.patch` changes
`ffx_frameinterpolation.h` as `fsr3-edge-fade.patch` left it. So change a
patch in a scratch repository that has those applied first. `patched/` is
written on every build, so work in `work/`; `tools\fetch-ffx.ps1` fills
`stock/`:

```sh
cd target/ffx-fg-v2.4.0
rm -rf work && cp -r stock work && cd work
git init -q && git config core.autocrlf false
git add -A && git commit -qm stock
# Each patch before <name> in PATCHES, in that order:
git apply --whitespace=nowarn ../../../patches/fsr3-edge-fade.patch
git add -A && git commit -qm before
# The patch being changed (skip for a new one), then edit the files:
git apply --whitespace=nowarn ../../../patches/<name>.patch
# Its description, then the new difference:
{ sed -n '/^diff --git /q;p' ../../../patches/<name>.patch; git diff; } > ../new.patch
mv ../new.patch ../../../patches/<name>.patch
```

The next build applies every patch again, so a later patch that no longer
fits the changed one stops it; redo that one the same way. The applier is
byte-exact on the hunks' lines (the `diff`/`index`/`---`/`+++`/`@@` lines may
end either way, so `git diff`'s LF there is fine): the patches are CRLF
(`.gitattributes` keeps them as written). A hunk is looked for where its
header puts it, moved by as many lines as the hunk before it was, else at the
nearest place after that where all its lines match, as `git apply` does;
there is no fuzz.

Tested with dxc 1.8.2502.11 (Windows SDK 10.0.26100.0), whose builds are
byte for byte the DXIL tested in game; another dxc may emit other bytes.

## Trying the passes without the game

A test runs AMD's own runtime on a made-up scene (a still car and its shadow on
a road that streams by) with AMD's passes and with ours, compares both with the
true picture between the two frames, also where the shade of something beside the road
passes, and prints the card's time. It needs an
AMD runtime folder and the Agility SDK (`target\release\deps\D3D12`):

```powershell
$env:LARP_FSR_PATH = '<folder of amd_fidelityfx_loader_dx12.dll>'
$env:LARP_FSR_FG_VERSION = '3.1'
cargo test --release -p larp-gpu --lib fgcar::card -- --ignored --nocapture
```
