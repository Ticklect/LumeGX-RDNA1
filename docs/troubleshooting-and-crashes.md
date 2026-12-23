# Troubleshooting, Exit Codes & Crash Address Self-Diagnosis

Use this guide to diagnose any startup error, exit code, or mid-game crash in seconds using `Larp\logs\play.log` and `Larp\data\7952987A\crashes.log`.

---

## 1. Quick Exit Code Lookup Table

| Exit Code (Decimal) | Hex Code | Meaning | Primary Fix |
|---|---|---|---|
| **`-2005270523`** | `0x887A0005` | `DXGI_ERROR_DEVICE_REMOVED` (GPU hung / driver reset) | **NVIDIA:** Run `larp.exe nv-profile --mb 2048` (or `1024`) as Admin.<br>**AMD / Low VRAM:** Use `series-s.cmd`, lower `stream_budget`, delete `Larp\cache`. |
| **`-1073741819`** | `0xC0000005` | Access Violation (most common during shader compile on **AMD RX 9060 XT / 9070 / 9070 XT**) | Update to **Enhanced v2+** (`SHA-256: 19FC9199...`), **delete `Larp\cache`**, and relaunch. |
| **`-1073740791`** | `0xC0000409` | Intentional abort (`WaterTarget: no host copy of the texture; stopping`) | **Laptops/Dual-GPU:** Force `Larp\bin\larp.exe` to **High Performance GPU** in Windows Graphics Settings.<br>**8 GB GPUs:** Use `series-s.cmd` and set `stream_budget = 2500` in `options.ini`. |
| **`-2147483645`** | `0x80000003` | Engine breakpoint / assertion (`int3`) | Check the `+0x...` offset in `Larp\data\7952987A\crashes.log` against **Section 3** below! (Usually missing `ttdb_graphics.ttpf` or custom `resolution` in `settings.ini`). |

---

## 2. Detailed Fixes for Common Errors

### A. `exit -2005270523` (`0x887A0005` / `0x887A0006` Device Removed)
- **On NVIDIA GPUs:** Almost always caused by NVIDIA's default **512 MiB shader heap** filling up once ~2,200+ ray-tracing/compute pipelines are loaded right after the loading screen.
  - **Fix:** Open **PowerShell as Administrator** and run one command:
    ```powershell
    & "C:\path\to\Larp\bin\larp.exe" nv-profile --mb 2048
    ```
    *(Use `--mb 1024` on 8 GB cards.)* Verify it applied by running `& "C:\path\to\Larp\bin\larp.exe" nv-profile`.
  - Make sure **Resizable BAR** is enabled in BIOS and Windows **Hardware-Accelerated GPU Scheduling (HAGS)** is on.
- **On AMD GPUs (e.g., RX 6700 XT / 6900 XT / 7000 / 9000):**
  - Launch with **`series-s.cmd`** first (Series X mode allocates significantly larger heaps and ray-tracing pools).
  - Delete `Larp\cache` after updating drivers or `larp.exe`.
  - In `options.ini`, set `stream_budget = 2500` (for 8–12 GB cards) to prevent VRAM eviction hangs during world entry.
  - **Removed a few seconds after entering the world, every run (`0x887A0006`):** from v1.1.8-amd the AMD build translates the pixel shaders that triggered this in another form by default (`LARP_NO_LIVE_QUADS`, #353). The log says so at start: `shader translation: killed pixels leave at the kill, not with their quad`. If that line is missing on an AMD card, the wrong build is running (the Stable `larp.exe` does not do this). The first start after updating translates the shaders and recompiles most pipelines once.
- **On cards without mesh shaders (RX 5000 / RDNA 1), removed at the same place every time:** the run after a GPU failure records where the card stopped (device-removed data). If it stopped in a mesh program the layer runs as compute passes ("records"), that program is written to `cache\shaders\records-leave-out-learned.txt`, and from the next start its pipelines are left out: what they draw is missing there, but the place can be passed. The start log names them (`pipelines left out ... removed the device in an earlier run on this PC`). So a crash at the same spot twice (the second one with device-removed data) is usually followed by a start that goes through. `LARP_RECORDS_LEARNED=0` (launcher **Extra** field) draws them again; deleting a line of that file forgets the program. Example: entering a trailer in the first mission on an RX 5700 (`95a773fcf109943d`, an interior's stencil prepass).

### B. `exit -1073741819` (`0xC0000005`) on AMD RX 9060 XT / RX 9070 / RX 9070 XT
- **Cause:** AMD's `amdxc64.dll` shader compiler had two null-pointer crashes on RDNA 3/4 drivers:
  1. When a buffer's `getDimensions` size query shared a uniform heap handle with the buffer's loads.
  2. When compiling pixel shader `cad3ecfdcdcf2a7d` (breakable-glass alpha prepass).
- **Fix:**
  1. Download the latest **`larp.exe`** from [`v2026.12.05-enhanced-v2`](https://github.com/gamingwithhomie/larp/releases/tag/v2026.12.05-enhanced-v2) (or newer) and place it in `Larp\bin\larp.exe`.
  2. **Delete the entire `Larp\cache` folder** (mandatory — otherwise previously cached DXIL before the translator fix will still be fed to `amdxc64.dll`!).
  3. Launch `series-s.cmd`.
  4. If a specific new shader hash still faults on an experimental AMD driver, you can skip it via `$env:LARP_LEAVE_OUT = '<16-char-hex-hash>'`.

### C. `exit -1073740791` (`WaterTarget: no host copy of the texture; stopping`)
- **Cause:** `larp` could not allocate the host D3D12 texture/readback copy for `WaterTarget` at startup.
- **At the first cutscene, it was often a GPU hang:** a removed device refuses every texture made after it, and the water's was the first. Newer builds report that case as `host GPU failure` (with the device-removed data, and DRED on for the next run), and otherwise name the refused texture and its D3D12 error on the crash line. If the card's memory was over its budget before the crash (`card memory: full` in `play.log`), lower `texture_detail` and the output resolution.
- **Fix 1 (90% of cases — Laptops & Desktop CPUs with iGPUs like Ryzen 7000/9000 or Intel non-F):**
  - Windows routed `larp.exe` to your integrated Radeon/Intel graphics instead of your dedicated GPU!
  - Go to **Windows Settings > System > Display > Graphics**, click **Add desktop app**, browse to `Larp\bin\larp.exe`, and set it to **High Performance**.
- **Fix 2 (Tight VRAM on 6–8 GB GPUs):**
  - Use **`series-s.cmd`** (not `series-x.cmd`).
  - Edit `Larp\options.ini` and set `stream_budget = 2000` (or `2500`).
  - Close VRAM-heavy background apps (web browsers, Wallpaper Engine, hardware-accelerated overlays).

### D. `Error: no replacement shaders: none of these folders exists`
- **Cause:** You ran `larp.exe` outside the Larp runtime folder (or compiled from source and ran `target\release\larp.exe` directly without `LARP_SHADER_REPLACE`).
- **Fix:** Copy `larp.exe` into your full Larp package's **`Larp\bin\`** folder (right beside `shader-replace\`, `dlss\`, and `fsr\`), and start the game via `series-s.cmd` or `series-x.cmd`.

### E. Command Prompt Opens and Closes Immediately
- **Cause:** Either `configure.cmd` was never run (`no game-dir.txt`), `game-dir.txt` points to the wrong folder (no `game_scarlett_master.exe`), `options.ini` has an invalid value (`frame_rate` only accepts `30`, `40`, or `60`), or you double-clicked `larp.exe` directly.
- **Fix:** Run `configure.cmd` first, check `Larp\options.ini`, and run `series-s.cmd` from an open Command Prompt window to read any error message printed.

---

## 3. Diagnosing `exit -2147483645` (`0x80000003`) by Exact Crash Offset

Whenever the game exits with **`-2147483645`**, open **`Larp\data\7952987A\crashes.log`** in Notepad and look at `#0` at the end of the file:
```text
larp: unhandled exception 0x80000003 at larp-image-b99f876b74d4a77f.dll+0x3e42541
```
Match the **`+0x...`** offset after `dll` to the table below:

### `+0x3e42541` — Crashes a Few Seconds After the Title Screen
- **Registers:** `rcx = 0x1f31873945e`, `rsi = 0xf98c39ca2f0cd62a`, `rdi = 0x29db39a8e9fc1f17`
- **Exact Cause:** Your game folder is missing **`data\ttdb\graphics\ttdb_graphics.ttpf`** (exact size **`34,411,776` bytes**). Certain repacks/downloads only have `ttdb_peds.ttpf`, `ttdb_props.ttpf`, and `textures_loose.ttpf` inside `data\ttdb\` with no `graphics\` subfolder. When the game looks up a graphics texture database key while entering the world, it hits this exact breakpoint.
- **Fix:** Check `<game_dir>\data\ttdb\graphics\ttdb_graphics.ttpf`. Restore/recheck that file from a complete game package, and verify `Larp\game-dir.txt` points to the complete game directory.

### `+0x247af2d` — Crashes Immediately at Startup (`System Init, Frame 0`) After Changing Resolution
- **Exact Cause:** Changing `resolution` in `Larp\data\7952987A\settings.ini` or the `F10` menu away from the console preset's native output size (`3840x2160` on `series-x.cmd`, `1920x1080` on `series-s.cmd`) — such as forcing `2560x1440` or `1920x1080` on Series X, or forcing an ultrawide size — causes the engine's UI render-target pool check to assert at `+0x247af2d`.
- **Fix:**
  1. Open `Larp\data\7952987A\settings.ini` and **delete the `resolution = ...` line** so the game boots cleanly again.
  2. Keep Output Resolution at default (`3840x2160` on Series X, `1920x1080` on Series S) and use **`Upscaler Scale`** in the `F10` menu (`DLSS Quality` / `Balanced` / `Performance`) to adjust internal rendering resolution!
  3. For **21:9 / 32:9 Ultrawide**, install the [VI-Ultrawide](https://github.com/outcome/VI-Ultrawide) mod rather than editing `settings.ini` alone.

### `+0x2219650` — Crashes During Boot Screens on Series S
- **Registers:** `rdx = rdi = 0x882000`, `r8 = rsi = 0x10000`
- **Exact Cause:** Series S mode does not support native `1920x1080` DLAA (`upscaler_scale = 1.0`).
- **Fix:** Open `Larp\data\7952987A\settings.ini` and change `upscaler_scale` to `quality` (`0.67`) or `performance` (`0.5`), or use `series-x.cmd`.

### `+0x2237178` or `+0x2237320` — Crashes Within 1 Second (`System Init, Frame 0`)
- **Exact Cause:** Package mount failure — `appdata0.rpf` is missing, corrupted, renamed (e.g. `appdata0 (1).rpf`), or `game_scarlett_master.exe` is in a parent folder above the `.rpf` files.
- **Fix:** Keep `game_scarlett_master.exe` in the exact same directory as `appdata0.rpf` and the other `.rpf` archives, and re-run `configure.cmd`.

### `+0x1ce6e13` or `+0x29defb1` — Crashes During Boot or 1–4 Minutes Into Loading Screen
- **Exact Cause:** Truncated or zero-filled `.rpf` files (often `pack\story000_restofworld\story000_restofworld.rpf` or `levels.rpf` from a paused/resumed torrent download that still shows the right file size).
- **Fix:** Run a **Force Recheck** in your torrent client on the game folder to repair corrupted blocks.

### `+0x4dcbc9d` — Crashes About 15 Seconds After Launch (`Frame: 82`)
- **Registers:** `rax = 0x17fb0`, `rbx = 0x50`, `rsi = r8 = 0x6c0`
- **Exact Cause:** The game could not set up your default playback device (it uses Windows spatial audio, `ISpatialAudioClient`, on it) and went on without an audio output. In that mode its audio mix takes the audio stream lock and returns without giving it back (a bug in the game that a console never reaches). The audio thread then waits on that lock forever, nothing empties the effect command buffers the game fills every tick, and the game breaks when one is full.
- **Fix:** Fixed in larp: the game's early return now goes through its own unlocking exit, so the game keeps running. It has no sound while it has no output, and the log says so (`audio: the title found no audio output it could use`); it may stay silent until the playback device changes or you restart the game. What may help: on the one PC where this was seen, the default playback device had never had its spatial sound set, and setting it once (**Settings → System → Sound → your device → Spatial sound → Windows Sonic for Headphones**, then back to **Off** if you like) made the game's setup succeed from then on. Which step of the setup failed there is not known.

### `+0x4da6315` — Crashes Mid-Game While the World Streams In
- **Registers:** `r11 = 0x50000000`, a small `rdx = rdi` (e.g. `0x5003`)
- **Exact Cause:** A damaged block in one of the big game archives. Just before the crash `play.log` has a line like `dstorage: request failed: zlib ... offset=18222034960 source_size=174460 destination_size=262144 ... hr=0x8007000d`: the compressed bytes the game read there do not unpack. The game then builds a model from them and stops at its own check of the model's internal pointers (`+0x4da6315`; one pointed nowhere). Seen on an RX 5700 XT (LumeGX-RDNA1 #14) with a damaged **`levels.rpf`**; the same block of a good copy unpacks to exactly the size asked. Newer builds name the file on that line (`file=...`) and say the file is most likely damaged.
- **Fix:** Run a **Force Recheck** in your torrent client on the game folder, or copy the named archive again from a complete game package. `levels.rpf` is `76,155,065,056` bytes. To check only the block from the example above (Data Version `930.048.020`), in PowerShell:
  ```powershell
  $p = 'C:\path\to\game\levels.rpf'
  $f = [IO.File]::OpenRead($p); $f.Position = 18222034960
  $b = New-Object byte[] 174460; $n = $f.Read($b, 0, $b.Length); $f.Close()
  (Get-Item $p).Length
  -join ([Security.Cryptography.SHA256]::Create().ComputeHash($b, 0, $n) | % { $_.ToString('X2') })
  ```
  A good file prints `76155065056` and `285558492EC90CBBC035953AFDFAF3DD8EEC897F732885E2D4623C912028D7A0`.

### `+0x2215c35` or `+0x23cf683` — Freeze for 30 Seconds Followed by Crash
- **Exact Cause:** The title's 30-second hang watchdog fired because the main loop stalled (usually heavy first-time shader compilation or disk I/O stall).
- **To see what stalled:** `set LARP_STACKS_AT_KILL=1` prints every thread's stack at the kill. **To ride out a stall:** `set LARP_TITLE_WATCHDOG=0` tells the watchdog to quit (a real hang then no longer ends by itself).
- **Fix:** Simply relaunch — already-compiled pipeline blobs in `Larp\cache` are kept, so the next start picks up right where it left off.

---

## 4. Visual, Audio & Input Quirks

- **Controller / Keyboard / Mouse Doesn't Respond at Title Screen:**
  - Wait for the pipeline compilation counter at the top of the screen to finish! Input is intentionally held until all queued pipelines finish compiling.
  - If a controller still doesn't respond afterward, close **Steam** (Steam Input hijacks controllers) and **DS4Windows** (not needed — DualSense & DS4 work natively in Enhanced `larp.exe`).
- **1440p Monitor Shows a White Picture When Pressing `Alt+Enter` on `series-x.cmd`:**
  - Known quirk when stretching a `3840x2160` Series X swapchain via `Alt+Enter` on certain `2560x1440` displays (opening the pause menu temporarily restores it).
  - **Workaround:** Play in the normal window (Windows DWM scales it cleanly without white-out), use a third-party borderless window utility (e.g. Borderless Gaming), or run `series-s.cmd`.
- **Missing Voices / Audio During Phone Calls:**
  - **Fixed in [`v2026.12.05-enhanced-v5`](https://github.com/gamingwithhomie/larp/releases/latest)+** — ported full `DECODE_CONVERT_OPUS` and `CONVERT_PCM` sample-rate conversion (`xapu.dll`) along with XMA2 overlap-buffer carry/resume (`acphal.dll` / `larp-formats`). Replace `Larp\bin\larp.exe` with the latest release.
  - *(Note: if the caller icon or subtitles shimmer/flicker while FSR Frame Generation is enabled, try toggling **Frame Generation: Off** in `F10`.)*
- **Windows Defender Flagging `larp.exe` / `larp.zip`:**
  - False positive: `larp.exe` is an unsigned Rust compatibility layer that maps and patches an Xbox PE executable in memory, which triggers generic heuristic detections. Full GPL-3.0 source is in this repository if you prefer to audit and run `cargo build --release -p larp` yourself.
- **GTX 10-Series (Pascal, e.g., GTX 1080 Ti) / Older GPUs Without DXR or Mesh Shaders:**
  - The game heavily uses DirectX 12 Ultimate features (Shader Model 6.6, hardware ray tracing / DXR, tiled resources). Cards without DXR / SM 6.6 (GTX 10-series, GTX 16-series) are not supported by Larp's GPU layer.
- **Linux / Proton (`vkd3d-proton`):**
  - Larp targets Windows 10/11 x64 D3D12 + NGX directly. For Linux/Proton, **Darner** currently includes dedicated Wine/Proton `/dev/shm` memory and compiler workarounds.

---

## 5. Field patterns: symptom → likely cause → check → mitigation → log to send

The patterns below come from anonymised log bundles sent in by players (23 bundles,
18 systems, mostly RX 5000 / RDNA 1, plus a few RDNA 2, Pascal and pre-RDNA 1
cards for contrast). They are the failures and slowdowns that actually recur in
those logs, in roughly the order players meet them.

Two ground rules for everything in this section:

- **"Lower your settings" is not a fix.** In the bundles reviewed, quality had
  already been cut in nearly every session that started (texture level down,
  draw/crowd/traffic percentages down, LOD scale halved or quartered) and the
  problems below still happened. Where a workaround below *does* cost picture
  quality, that cost is stated next to it, so you can decide knowingly — and
  where a settings change is suggested purely as a one-run test to confirm a
  diagnosis, it says so; put the setting back afterwards.
- **Send the log from the run that failed, not a later clean run.** Several
  patterns below are only diagnosable from the failing run's own lines. The
  one-click bundle is `larp.exe zip-logs` (section 6); it strips
  your Windows username from paths. Add your GPU model + VRAM, driver version,
  CPU, RAM, LumeGX version, and whether you launched the Series S or Series X
  profile. If you use any injected upscaler/sharpening proxy or overlay
  (for example an OptiScaler/HelixSR-style proxy, RTSS, or a capture overlay),
  say so — it changes how several signatures below are read.

Quick finder:

| You see | Go to |
|---|---|
| Exit `-2005270523` / `0x887A0005`–`0x887A0007`, "device removed/hung" | 5.1 |
| Exit `-1073741819` / `0xC0000005`, write to address 0, title offset `+0x23cf683` | 5.2 |
| `0x8007000E` allocation failures, "commit pressure: tight", VRAM looks low | 5.3 |
| Crash entering the world, only with a stacked upscaler/proxy/overlay | 5.4 |
| Starts, renders nothing, stops seconds in with a `WaterTarget` copyback line (pre-RDNA 1 card) | 5.5 |
| FPS collapses after changing upscaler or its mode in F10, VRAM balloons, lowering resolution doesn't recover it | 5.6 |
| Frame generation multiplier isn't what you picked, or motion judders despite a high FPS counter | 5.7 |
| Geometry/textures/shadows pop in late, long pauses when new areas load | 5.8 |
| Rhythmic stutter, `card memory: full` lines, shared GPU memory climbing | 5.9 |

### 5.1 Device removed / device hung (`0x887A0005`, `0x887A0006`, `0x887A0007`)

- **Symptom.** The game exits with `-2005270523`, or `play.log` ends with a
  device-removed/hung error on submit, list reset or list close. In the field
  bundles this appeared on RDNA 1, RDNA 2 and Pascal alike, sometimes with only
  one command list sent ahead — so it is not RDNA 1-specific, and it is not
  explained by queue depth alone.
- **Likely cause.** The GPU or driver stopped and Windows removed the device.
  Without device-removed data (DRED) the log cannot distinguish an invalid
  command from a driver reset or a watchdog timeout — in most field bundles
  breadcrumbs/DRED were off, which made the crash unactionable. That missing
  evidence, not your settings, is usually the blocker.
- **What to check.**
  1. Was this the *second* run after a GPU failure? DRED turns itself on for one
     run after a run that ended in a host GPU failure (`LARP_D3D12_DRED`); the
     start of `play.log` says so. That run's log names the command each list
     stopped at and the faulting GPU address — it is the valuable one.
  2. Does it stop at the same place every time (same door, same interior, same
     mission beat)? A repeatable spot points at a specific program; a random
     spot points elsewhere.
  3. On NVIDIA, check the shader-heap profile first (section 2A:
     `larp.exe nv-profile --mb 2048`, or `1024` on 8 GB cards). On AMD, check
     the log line saying killed pixels leave at the kill (section 2A) so you
     know the AMD translation path is actually running.
  4. Note driver version and whether the driver itself reported a reset
     (Windows Event Viewer / AMD Software notification). A whole-desktop
     flicker or driver-reset toast means the driver restarted, not just the game.
- **Quality-preserving mitigation.**
  - Reproduce once with DRED on (`LARP_D3D12_DRED=1` in the launcher's Extra
    field if it did not turn itself on) and send that bundle. This costs a
    small amount of CPU, no picture quality.
  - On cards without mesh shaders, if the DRED run stopped in a mesh program
    run as compute "records", that program is learned and left out from the
    next start, so the place can usually be passed (section 2A).
    **Quality cost, disclosed:** what those left-out pipelines draw is missing
    in that spot until the learned entry is removed
    (`LARP_RECORDS_LEARNED=0` draws them again). It is a way past a hang, not
    a free fix.
  - Do not delete `Larp\cache` as a first step for this signature: it forces a
    long pipeline recompile and destroys the cache state that helps diagnosis.
    Cache deletion is for stale-translator cases (section 2B), not device removal.
- **Log to send.** The `zip-logs` bundle from the DRED run (not the first
  crash), plus: exact spot/action, whether it repeats there, driver version,
  and whether Windows showed a driver reset.

### 5.2 Access violation writing to address 0 at title `+0x23cf683`

- **Symptom.** Exit `-1073741819` (`0xC0000005`); the newest entry in
  `crashes.log` is a write to address 0 at the same title offset
  (`+0x23cf683`) with the same short stack. This was the single most
  reproducible crash signature across systems in the field bundles — seen on
  five different systems, at texture-full and texture-reduced settings, with
  frame generation on and off.
- **Likely cause.** A title thread dereferences a null object — either
  something the layer was supposed to provide or populate, or a title bug the
  layer exposes. It is **not** correlated with the settings in the bundles, so
  no settings change is known to prevent it, and none is recommended here.
- **What to check.**
  1. Confirm the offset in `crashes.log` really is `+0x23cf683` and the fault
     is a write to address 0. A different offset is a different bug (section 3
     covers the breakpoint offsets; scattered one-off AVs at many offsets on
     one machine are yet another pattern — send those too, they are not this).
  2. Note what you were doing in the seconds before (entering/exiting an
     interior, starting a mission, opening a menu), and roughly how long the
     session had run.
  3. Note mods, proxies and overlays in use, and the LumeGX version. The
     signature spans versions, so the version still matters for narrowing it.
- **Quality-preserving mitigation.** None known on the player side, and that
  is the honest answer: relaunching usually runs fine for a while (the same
  systems also had clean sessions at the same settings). Do not cut texture,
  LOD or draw settings chasing this one — the field data says they do not
  move it. If it repeats at the same in-game action every time, say so
  explicitly in the report; repeatability is the most useful clue there is.
- **Log to send.** `zip-logs` bundle from the crashing session, the
  `crashes.log` entry (it is inside the bundle), what you were doing, session
  length, and whether the same action repeats it.

### 5.3 Out of memory / commit critical (`0x8007000E`) while VRAM looks fine

- **Symptom.** Repeated `no host texture … 0x8007000E` or command-list-close
  allocation failures, sometimes a `bad_alloc` cascade, ending in a crash —
  while the `card memory:` lines show card-own VRAM well under budget. The
  preceding signal in the field bundles was the layer's own
  `commit pressure: tight` warning, present in every session of the one system
  that crashed this way repeatedly.
- **Likely cause.** System commit (RAM + pagefile headroom), not card VRAM, is
  exhausted: host allocations fail even though the card has room. Checking only
  the VRAM number therefore misleads — this is the pattern where "VRAM is
  fine" and "out of memory" are both true.
- **What to check.**
  1. Search `play.log` for `commit pressure`. If it says tight/critical before
     the failures, this is your pattern.
  2. In Task Manager → Performance → Memory, check **Committed** against its
     limit while the game runs, and how much RAM other programs hold. Browsers,
     launchers, capture software and overlays all spend commit.
  3. Check the Windows pagefile setting (System → Advanced → Virtual memory).
     A disabled or very small fixed pagefile shrinks commit headroom even with
     free RAM.
- **Quality-preserving mitigation.**
  - Close commit-heavy background programs before launching. No quality cost.
  - Leave virtual memory on "Automatically manage" (or raise the pagefile
    limit on an SSD with space) so commit can grow. No quality cost; it uses
    disk space.
  - Remove stacked proxies/overlays for one run as an A/B test (see 5.4): each
    injected context spends commit of its own. If the crash goes away, the
    stack — not the game settings — was the pressure. **Quality cost,
    disclosed:** if the proxy was providing your sharpening/upscaling, that
    look changes for that run; this is a diagnostic step, not a verdict that
    you must play without it.
  - Reducing texture level or stream budget may delay this crash by spending
    less, but it does not fix commit exhaustion and it costs picture quality,
    so it is not presented here as the fix.
- **Log to send.** Bundle from the crashing run, your RAM size, pagefile
  setting, Committed value if you caught it, and the list of proxies/overlays
  running.

### 5.4 Crash entering the world with a stacked upscaler / proxy

- **Symptom.** Menu runs, world entry crashes — in the clearest field example,
  two of two attempts, within about a minute, with allocation failures (5.3)
  and a crash stack inside an injected proxy DLL, on an 8 GB RDNA 1 card at
  1440p with full textures. The same class of system also accumulated dozens
  of historical crash entries of several kinds, i.e. it was marginal, not
  deterministically broken.
- **Likely cause.** Stacked contexts: an injected upscaler proxy plus a second
  scaler/sharpening stage plus overlay hooks each hold their own textures,
  swapchains and commit, on top of the layer's own. World entry is when
  streaming, pipeline creation and all of those contexts peak at once. Logs
  alone cannot separate "the layer", "the proxy" and "the settings" on such a
  system — only an A/B run can.
- **What to check.**
  1. List every injected piece: proxy upscaler, sharpening injector, overlay,
     capture hook. Check `play.log` for which upscaler and frame generation
     actually ran (see 5.7) — what you selected and what ran may differ.
  2. Check output resolution vs internal resolution: a 4K swapchain under a
     1440p render (seen in the field) spends memory and present time for no
     extra detail.
  3. Check for `commit pressure: tight` in the menu already (5.3). If commit
     is tight before world entry, world entry is where it will fail.
- **Quality-preserving mitigation.**
  - One upscaler at a time: use the layer's built-in upscaler choice **or**
    the proxy, not both stacked, and restart the game after changing which
    (see 5.6). **Quality cost, disclosed:** different upscalers look
    different; pick the one whose picture you prefer, but do not pay for two.
  - Keep the same output/swapchain resolution across the A/B. A smaller
    internal render does not make output pixels disposable: changing the output
    can change reconstruction, downsampling and UI sharpness.
  - A/B test with the proxy and overlay fully off, same settings, same save,
    same world entry. If it passes, re-add one piece at a time. This is the
    only way to attribute the crash, and the result is exactly what a report
    needs.
- **Log to send.** Two bundles if you can: the crashing stacked run and the
  proxy-off A/B run, with the exact proxy/overlay names and versions, selected
  vs actual upscaler, and output/internal resolutions.

### 5.5 No D3D12 device: pre-RDNA 1 (GCN/Polaris) card starts headless, then stops

- **Symptom.** The game appears to start, renders nothing (or a black window),
  and stops within seconds with a `WaterTarget` copyback/readback line. In the
  field example (an RX 590-class GCN card, already at minimal settings) the
  identical stop happened on retry minutes later.
- **Likely cause.** The card lacks D3D12 enhanced barriers, so the adapter is
  skipped, no host D3D12 device is created, and the process runs headless
  until copyback aborts. This is a support-boundary problem, not a settings
  problem: that system was already at 720p with reduced textures and draw
  distance, and it changed nothing. Pre-RDNA 1 cards are outside the supported
  range (RDNA 1 / RX 5000 is the floor this branch targets); the bug is that
  the failure is late and cryptic instead of a clear message at startup.
- **What to check.**
  1. Search `play.log` for the adapter being skipped / `no D3D12 device`. If
     present, this is your pattern and retrying will hit the same wall.
  2. If your PC also has a newer dedicated GPU (or the game may have picked an
     integrated GPU), rule that out first: force `Larp\bin\larp.exe` to the
     High Performance GPU in Windows Graphics settings (section 2C) and check
     the log names the adapter you expect.
- **Quality-preserving mitigation.** None on a genuinely pre-RDNA 1 card —
  no setting creates a missing hardware feature, and lowering settings is
  not a workaround. If a supported GPU is present but was not selected,
  selecting it (above) is the whole fix, at no quality cost.
- **Log to send.** Bundle plus exact GPU model. Even though the card is
  unsupported, the log is useful: it is the evidence for failing fast with a
  named "GPU unsupported" message instead of a copyback stop.

### 5.6 Upscaler mode-change VRAM collapse (FPS falls off a cliff after an F10 change)

- **Symptom.** After cycling upscaler or its mode in F10 (for example
  Quality → Performance → Native → Ultra Performance, or switching upscaler
  family), FPS collapses over the following minutes — field examples fell
  from ~20 to ~7 and ~18 to ~4 FPS — while reported VRAM climbs far past the
  card's budget (own-memory readings of roughly 9.3 GB and 11.4 GB on 8 GB
  cards, alias/texture pools growing several-fold). Lowering resolution
  afterwards does **not** recover it. Sessions ended cleanly; this is a
  collapse, not a crash.
- **Likely cause.** Changing upscaler mode appears to retain/duplicate the old
  context's textures and alias pool instead of releasing or reusing them, so
  each change stacks another copy until the card pages heavily. It is related
  to the known F10 frame-rebuild FPS drop in the README (extra passes after a
  rebuild), but the VRAM growth is the distinguishing sign.
- **What to check.**
  1. Did the collapse follow an upscaler/mode/TAA/frame-generation change in
     F10 during the same session? Check the `card memory:` lines before and
     after the change: own-memory and pool sizes stepping up at the change
     and never coming back down is the signature.
  2. Rule out plain paging (5.9): paging stutter tracks where you are in the
     world; this collapse tracks the settings change and persists everywhere.
- **Quality-preserving mitigation.**
  - Choose upscaler and mode **before** entering the world, then restart the
    game after changing them. Restarting releases the retained copies; the
    picture is identical to the same settings chosen fresh. No quality cost,
    only the restart.
  - Change one thing at a time between restarts when comparing modes, so a
    comparison is not polluted by retained memory from the previous mode.
  - Do not chase the collapse by lowering resolution/texture/LOD in the same
    session: field logs show it does not recover, and you would be left with
    reduced quality *and* the collapse. Restart first, then judge performance
    at the quality you actually want.
- **Log to send.** Bundle from a session where you changed mode mid-session
  and it collapsed, noting the sequence of modes and roughly when you changed
  them, plus your card's VRAM size. The before/after `card memory:` lines are
  the evidence.

### 5.7 Silent frame-generation fallback (multiplier isn't what you picked; judder at high FPS)

- **Symptom.** You selected one frame-generation option/multiplier and got
  another, with no message: in the field bundles, DLSS frame generation never
  actually ran on the AMD systems that selected it, and FSR 4x ran as 2x in
  the bundles that selected 4x. Separately, motion can judder badly despite a
  high FPS counter — generated frames bunching together (many very short
  intervals) or arriving with long gaps.
- **Likely cause.** Two different things. (a) Substitution: DLSS frame
  generation needs an NVIDIA card; without one, the launcher maps 2x to FSR
  frame generation and 3x/4x to motion-vector frame generation (MVFG). Other
  downgrades (FSR 4x → 2x) were observed without a logged reason. (b) Pacing:
  at the ~20 FPS base rates common on RDNA 1, generated frames are only as
  even as their pacing; field logs show MVFG 3x/4x producing many sub-8 ms
  intervals (bunching) and FSR FG producing many long intervals. The FPS
  counter counts frames; it does not promise they are evenly spaced.
- **What to check.**
  1. Compare what you selected (launcher/F10) with what `play.log` says
     actually ran — upscaler, frame-generation kind and multiplier. Trust the
     log.
  2. Check the base (pre-generation) frame rate. Frame generation multiplies
     a base rate; it does not fix a low or uneven one, and judder that tracks
     busy scenes is usually base-rate/pacing, not the multiplier.
  3. If the picture shimmers or subtitles flicker with FSR frame generation,
     note it — that is a known interaction (section 4), separate from pacing.
- **Quality-preserving mitigation.**
  - On AMD, select the frame generation that will actually run (FSR or MVFG)
    rather than a DLSS option that will be substituted, so the choice — and
    its look — is yours. No quality cost; it removes a surprise.
  - If judder is the complaint, try the next multiplier down (or off) for one
    run as a pacing test. **Cost, disclosed:** fewer generated frames means a
    lower displayed rate and less smooth motion if pacing was fine; it does
    not change the rendered picture quality of real frames. Keep whichever
    *feels* smoother, not whichever shows the bigger counter.
  - Do not raise internal resolution or texture settings to "feed" frame
    generation; that lowers the base rate it multiplies.
- **Log to send.** Bundle plus selected vs actual frame generation (from the
  log), base FPS if shown, and whether the judder is constant or scene-bound.

### 5.8 Pipeline queue pop-in and long first-load pauses

- **Symptom.** Geometry, textures or shadows appear late as you move; long
  pauses when entering new areas; the menu "compiling pipelines" count takes
  a long while, or the queue never seems to drain. In field bundles, most
  sessions drained the pipeline queue, but a substantial minority ended with
  thousands to tens of thousands still queued, and single cold waits reached
  over two seconds.
- **Likely cause.** Pipelines are still being compiled in the background
  while you play (`LARP_PIPELINE_HOLD=drawn` releases the game before every
  pipeline is made). A draw whose pipeline is not ready waits for it — that
  wait is the pause — and content streams in behind the same queue, which
  reads as pop-in. A first run, a new build, or a deleted cache makes this
  far worse because tens of thousands of pipelines must be made again.
  Pop-in can also be the already-paid price of reduced LOD/texture settings
  plus paging (5.9); the queue is the cause to check first because it is
  fixable without touching quality.
- **What to check.**
  1. Is this the first run of a build, or after deleting `Larp\cache`? Then a
     long compile is expected once; what is made is kept on disk.
  2. In `play.log`, look for pipeline queue counts and whether the queue
     drains during the session, and for the line saying every queued pipeline
     is made and the title gets its input.
  3. How many CPU cores do you have, and what is
     `LARP_PIPELINE_BACKGROUND_THREADS`? On a 4-core CPU, more background
     workers starve the game itself; the RX 5700 XT script's two workers are
     deliberate.
- **Quality-preserving mitigation.**
  - Let the first compile finish at the menu (input is held until the count
    completes) instead of forcing into the world; later runs reuse the cache.
    No quality cost, only the one-time wait.
  - If pop-in/pauses persist in later runs, try `LARP_PIPELINE_HOLD=all` for
    one run: the game is held at the menu until every known pipeline is made,
    then plays without cold waits. **Cost, disclosed:** a longer menu wait;
    no picture-quality cost.
  - Do not delete `Larp\cache` to fix pop-in — it resets you to the worst
    case. (Cache deletion remains the fix for stale-translator crashes,
    section 2B, where the recompile is the point.)
  - Settings that leave unready draws out instead of waiting trade the pause
    for temporarily missing geometry. **Quality cost, disclosed:** that is a
    picture change, not a fix, and it is not recommended here.
- **Log to send.** Bundle from a run with the pop-in/pauses (not the first
  compile run), noting first-run vs later-run, CPU core count, and your
  `LARP_PIPELINE_HOLD` / background-thread values if you set them.

### 5.9 Paging stutter (`card memory: full`, shared memory climbing)

- **Symptom.** Rhythmic stutter and texture pop-in in busy areas, worst at
  native/1440p or Series X profile on 8 GB cards; `play.log` shows
  `card memory: full` lines (in use past budget for sustained periods) and
  shared GPU memory climbing as the system moves data to system RAM. Note
  what paging is **not**: in the field bundles the most over-budget sessions
  ended cleanly, and crashes happened at low VRAM — over-budget paging makes
  the game slow, but by itself it did not explain the crashes. The one 6 GB
  system in the set, at a modest internal resolution with frame generation
  off, never paged and was among the fastest — paging tracks residency and
  internal resolution, not simply card size.
- **Likely cause.** Total residency (the layer's pools, alias textures, title
  copies, upscaler/frame-generation contexts) exceeds the card budget, so
  Windows pages part of it to system RAM and every access to a paged resource
  stalls. Stacked proxies (5.4) and retained upscaler contexts (5.6) both
  feed this; check those first, because they are reclaimable without quality
  loss.
- **What to check.**
  1. The `card memory:` lines every ~10 s: own-memory vs budget, shared
     memory, and the largest pools. Sustained over-budget with rising shared
     memory is paging; brief excursions are not.
  2. Did you change upscaler/mode this session (5.6), or stack a proxy (5.4)?
     Either can manufacture the overage.
  3. Internal resolution and profile: native/1440p and Series X residency on
     an 8 GB card is where sustained paging concentrated in the field.
  4. Other GPU-memory users: browsers, overlays, capture, a second game/launcher.
- **Quality-preserving mitigation.**
  - Restart after upscaler/mode changes (5.6) and run one upscaler, not a
    stack (5.4). Reclaiming duplicated/retained memory is free quality.
  - Close other GPU-memory-heavy programs. No quality cost.
  - Keep `stream_budget` on auto unless you have a measured reason: the auto
    budget is sized from your card, and hand-raising it spends residency the
    card may not have. (Hand-*lowering* it starves streaming and worsens
    pop-in; the README's RX 5700 XT notes record 1500 MB starving the title.)
  - Enable Resizable BAR if your platform supports it (README, RX 5700 XT
    steps): the title's graphics heap is then written straight into card
    memory instead of thousands of copies a frame. No quality cost; needs a
    BIOS/driver change and reboot.
  - As a **one-run diagnostic only**, dropping internal resolution one step
    (for example a lower upscaler mode, chosen before launch, then restart)
    confirms paging if stutter tracks it. **Quality cost, disclosed:** a
    lower internal resolution is a softer picture. If the test confirms
    paging, the report — with `card memory:` lines at the quality you want —
    is worth more than silently playing at reduced quality, because the
    residency overhead is the thing to fix.
- **Log to send.** Bundle from a stuttering session at your normal quality
  settings, with internal/output resolution, profile (Series S/X), upscaler
  and frame generation actually running, and whether you had changed modes
  mid-session.

### A note on clean exits that look like crashes

A normal window-close still ends with "did not finish suspending in time" and
a shader-cache drain in essentially every field bundle. That is the normal
exit path, not a crash signature — do not report it as one, and do not let it
distract from the real signature above it in the log.

---

## 6. How to Report a Bug Properly (`larp zip-logs`)

If your issue isn't solved above, bundle your logs safely in one click (this **automatically strips your Windows username** from all paths!):

1. Open **PowerShell** or **Command Prompt** and run:
   ```powershell
   & "C:\path\to\Larp\bin\larp.exe" zip-logs
   ```
2. Find the generated `larp-logs-<timestamp>.zip` inside **`Larp\logs\`**.
3. Open a new issue at **[github.com/gamingwithhomie/larp/issues](https://github.com/gamingwithhomie/larp/issues)** and attach:
   - The `larp-logs-*.zip` file
   - Your **GPU model + VRAM**, **driver version**, **CPU**, and **RAM**
   - Whether you launched **`series-s.cmd`** or **`series-x.cmd`**
