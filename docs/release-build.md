# Release build: fat LTO, and PGO after it

`cargo build --release -p larp` is the release build. Its profile is in the
workspace `Cargo.toml`:

```toml
[profile.release]
debug = "line-tables-only"
lto = "fat"
codegen-units = 1
```

## Why fat LTO and one codegen unit

Every title call enters `larp-hle` and crosses into `larp-gpu`, and the
recording threads cross crate lines (descriptor records, barrier lists,
shader translation) thousands of times a frame. Thin LTO already let some of
that inline; fat LTO gives the optimiser the whole program at once, so
cross-crate inlining, dead-code removal and constant propagation are decided
with every caller in view, and `codegen-units = 1` stops each crate being
split into pieces that cannot inline into each other. The expected gain is a
few percent of average CPU on the layer's own code (the same change is
credited with roughly 4–6% in sibling layers, on other hardware; that number
has not been measured here and is not claimed for RDNA 1 or small CPUs until
it is). It changes no setting, no shader and no picture: it is the same
source compiled harder.

The cost is build time and memory at link: a clean release build takes
noticeably longer than the thin-LTO one, and the final link is a single
large job. For a quick iteration build that will not be measured or shipped,
the old settings are one flag away and need no edit:

```powershell
cargo build --release -p larp --config 'profile.release.lto="thin"' --config 'profile.release.codegen-units=16'
```

The `diag` and `tracy` profiles inherit `release`, so they get fat LTO too:
a diagnostic or profiling build whose code generation differs from the
shipped one measures a program nobody runs. Use the override above for
either if build time matters more than representativeness that day.

## What is deliberately not in the profile

- **No `target-cpu`.** Nothing raises the instruction-set floor: the build
  stays at the default x86-64 baseline, so it runs on the older and smaller
  CPUs this layer is used with. (SIMD that matters — zlib, BCPack — is
  already chosen at runtime by CPU detection in the code.) A
  `-C target-cpu=x86-64-v3` build would refuse to start on CPUs without
  AVX2/BMI2 and is not a release setting here, whatever it does to a
  benchmark.
- **No `panic = "abort"`.** Panics are caught on purpose: a panic on a
  DirectStorage worker or the texture thread fails that request alone
  (`catch_unwind` in `larp-hle`'s DirectStorage module, `larp-gpu`'s texture
  events, and others), and the panic hook writes the crash log. Aborting
  would turn those contained failures into process exits for a small size
  and speed gain.
- **No `strip`, and `debug = "line-tables-only"` stays.** `larp.pdb` beside
  `larp.exe` is read at runtime: `LARP_SAMPLE` names the innermost
  `larp.exe` function, inlined ones included, and its source line from the
  PDB through DbgHelp, and crash backtraces name our frames the same way.
  Stripping symbols or dropping the line tables would blind exactly the
  support tooling a release build is diagnosed with. Ship the PDB beside
  the exe as now.
- **No fast-math equivalent.** Rust has no such switch in the profile and
  none is added through `RUSTFLAGS`: floating-point semantics, and with them
  the picture, are unchanged.

Fat LTO covers the Rust crates. The C/C++ parts (mimalloc, D3D12MA, the
Tracy client) are still compiled by their build scripts as before and are
not LTO'd into the Rust code; that would need linker-plugin LTO and is a
separate, unmeasured change.

## PGO: the step after this, not in this change

Profile-guided optimisation is not wired up: there is no CI release
pipeline, no training harness and no checked-in profile, and a profile
trained on the wrong machine or route can make the shipped build slower on
the machines that matter. When it is done, it is done like this, on Windows,
and the result is measured before it ships:

1. Build the instrumented binary with the same release profile (fat LTO
   included) and a fresh profile directory:

   ```powershell
   $env:RUSTFLAGS = "-Cprofile-generate=$PWD\target\pgo-data"
   cargo build --release -p larp --target-dir target\pgo-instrumented
   ```

2. Train it on representative hardware and a representative route — an
   RDNA 1 card (RX 5600/5700 XT) with a small CPU, not only a fast desktop:
   run `target\pgo-instrumented\release\larp.exe` through the title to the
   menu, into the world, and along the usual measurement route for several
   minutes, with the shipped default settings. The instrumented build is
   slower; that is expected and is not a result. On exit it writes
   `.profraw` files into `target\pgo-data`.
3. Merge the profile with the `llvm-profdata` that matches the pinned
   toolchain (`rustup component add llvm-tools` puts it under the
   toolchain's `lib\rustlib\x86_64-pc-windows-msvc\bin`):

   ```powershell
   llvm-profdata merge -o target\pgo-data\merged.profdata target\pgo-data\*.profraw
   ```

4. Build the optimised binary from that profile, in its own target folder
   so the plain release build survives for comparison:

   ```powershell
   $env:RUSTFLAGS = "-Cprofile-use=$PWD\target\pgo-data\merged.profdata"
   cargo build --release -p larp --target-dir target\pgo
   Remove-Item Env:RUSTFLAGS
   ```

   A missing or stale profile is a build error here, not a silent fallback,
   which is what we want: never ship a "PGO" build whose profile provenance
   is unknown. Record beside the release which machine, card, settings and
   route trained it, and the commit it was trained from; retrain when the
   hot paths move.
5. Measure it against the plain fat-LTO build on the same machine and
   route (median and p95/p99 frame times, 1%/0.1% lows, title fps separate
   from generated fps), on the RDNA 1 / small-CPU machine as well as a fast
   one. Ship the PGO build only if it wins there; keep the plain build as
   the fallback either way. The instruction-set floor does not move for
   PGO either: no `target-cpu` in `RUSTFLAGS` at any step.
