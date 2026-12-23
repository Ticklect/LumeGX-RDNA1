# Troubleshooting, Exit Codes & Crash Address Self-Diagnosis

Use this guide to diagnose any startup error, exit code, or mid-game crash in seconds using `Larp\logs\play.log` and `Larp\data\7952987A\crashes.log`.

`play.log` is the last run's. When the launcher starts the game again after a run that crashed, or that stopped with no end mark (closed by force, a power cut, the driver taking Windows down), it first keeps that run's log as `Larp\logs\play-<date>-<time>.log` (UTC), the newest three. The first line of each entry in `crashes.log` names the build, the run and that log, the card and its driver (`play log not kept`: the game was started without the launcher):
```text
unix time 1797926089, process 12152, LumeGX 1.0.12 (commit 0123456789ab), run 20261222-074200, play log play-20261222-074200.log, AMD Radeon RX 5700 XT (1002:731f), driver 32.0.21045.29003
```

---

## 1. Quick Exit Code Lookup Table

| Exit Code (Decimal) | Hex Code | Meaning | Primary Fix |
|---|---|---|---|
| **`-2005270523`** | `0x887A0005` | `DXGI_ERROR_DEVICE_REMOVED` (GPU hung / driver reset) | **NVIDIA:** Run `larp.exe nv-profile --mb 2048` (or `1024`) as Admin.<br>**AMD / Low VRAM:** Use `series-s.cmd`, a lighter upscaler mode or a lower resolution, delete `Larp\cache`. |
| **`-1073741819`** | `0xC0000005` | Access Violation (most common during shader compile on **AMD RX 9060 XT / 9070 / 9070 XT**) | Update to **Enhanced v2+** (`SHA-256: 19FC9199...`), **delete `Larp\cache`**, and relaunch. |
| **`-1073740791`** | `0xC0000409` | Intentional abort (`WaterTarget: no host copy of the texture; stopping`) | **Laptops/Dual-GPU:** Force `Larp\bin\larp.exe` to **High Performance GPU** in Windows Graphics Settings.<br>**8 GB GPUs:** Use `series-s.cmd` and a lighter upscaler mode or a lower resolution, and leave `stream_budget = auto`. |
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
  - In `options.ini`, use a lighter upscaler mode or a lower resolution (8–12 GB cards) to prevent VRAM eviction hangs during world entry. Leave `stream_budget = auto`.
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
- **Cause:** `larp` could not allocate the host D3D12 texture/readback copy for `WaterTarget` at startup. Up to 1.0.11 this was also how the game ended with no usable graphics card at all; since then it stops before that with `LumeGX cannot use this PC's graphics`, each card with what it lacks, and the D3D12 runtime in use. With `no D3D12 enhanced barriers` and the runtime `bin\D3D12\D3D12Core.dll`, the card or its driver cannot run LumeGX: see [Graphics cards that cannot run it](../README.md#graphics-cards-that-cannot-run-it).
- **At the first cutscene, it was often a GPU hang:** a removed device refuses every texture made after it, and the water's was the first. Newer builds report that case as `host GPU failure` (with the device-removed data, and DRED on for the next run), and otherwise name the refused texture and its D3D12 error on the crash line. If the card's memory was over its budget before the crash (`card memory: full` in `play.log`), lower `texture_detail` and the output resolution.
- **Fix 1 (90% of cases — Laptops & Desktop CPUs with iGPUs like Ryzen 7000/9000 or Intel non-F):**
  - Windows routed `larp.exe` to your integrated Radeon/Intel graphics instead of your dedicated GPU!
  - Go to **Windows Settings > System > Display > Graphics**, click **Add desktop app**, browse to `Larp\bin\larp.exe`, and set it to **High Performance**.
- **Fix 2 (Tight VRAM on 6–8 GB GPUs):**
  - Use **`series-s.cmd`** (not `series-x.cmd`).
  - Edit `Larp\options.ini` and use a lighter upscaler mode or a lower resolution. Leave `stream_budget = auto`.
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

### `+0x108557` or `+0x4f28e0f` — Crashes Mid-Game, at Different Moments
- **Exact Cause:** The same damage as `+0x4da6315` above: a model whose vertices or material could not be read, because the archive it is in is damaged or was cut short. The crash record names the file (`damaged game file: ...`), and the launcher tells you after the crash.
- **Fix:** Copy the named archive again from a complete game package.

### `+0x581528d` — Crashes at Every Load of a Save
- **Exact Cause:** The game found its list of vehicles in an archive but could not load it: one of the `.rpf` archives is damaged or cut short.
- **Fix:** Run a **Force Recheck** on the game folder. The launcher compares the archives' sizes when you press PLAY and names one that is too short.

### `0x887E0003` — Crashes at the Start or When the Graphics Device Is Made
- **Exact Cause:** Not a game address: Windows' answer when `bin\D3D12\D3D12Core.dll` is missing or is not the version LumeGX asks for (it is often lost when only `bin\larp.exe` is copied, or removed by an antivirus).
- **Fix:** In the launcher, press **PLAY** and let it get the file, or use **Tools > Status**.

### `+0x19f4f58` — No Start: the Low 4 GB of Addresses Are Taken
- **Exact Cause:** The game needs 185 MB below the 4 GB address. A `dxgi.dll` in `bin` (OptiScaler, ReShade) that starts the graphics driver as it loads let the driver take that space first. Newer builds keep it before they load such a file.
- **Fix:** Update LumeGX, or start once without the `dxgi.dll`.

### `0xC00000FD`, `0xC0000374` or `0xC0000409` — Ends Without an Address in the Game
- **What they are:** a full stack, a damaged heap, and a program's own emergency stop. Newer builds write a record for the first two, and the launcher takes the third from Windows' event log. A line `another program's file: ...` in the record names a mod or overlay the crash happened in: take it out or close that program first.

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

## 5. How to Report a Bug Properly (`larp zip-logs`)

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
