# Frequently Asked Questions (Community Q&A)

Answers to the most common questions from Reddit and GitHub Issues.

---

### 1. Why is `larp`'s RAM usage (~10 GB) and FPS so much better than earlier builds? How does it handle UMA?
Console titles expect a 16 GB **Unified Memory Architecture (UMA)** where CPU and GPU share the same physical RAM. Earlier layers spent heavy CPU/PCIe time comparing, guarding, and mirroring memory pages every frame. `larp` avoids that overhead in four ways:
1. **Direct Graphics Heap Feed (`heapfeed.rs`):** Feeds the title's graphics heap (`0x10340000+0xae00000`) into a single GPU buffer over the async copy queue at title announcements — no page guards, no byte-by-byte CPU diffing, and no readbacks.
2. **D3D12 Tiled / Reserved Resources (`sparse.rs`):** Ray-tracing acceleration structures (BVH), triangle position pools, and streamed geometry use hardware tiled resources (`Tier 2+`), mapping physical VRAM tiles only where used.
3. **Pooled Placed Textures (`texheap.rs`):** Cuts textures from 64 MB `D3D12MemAlloc` heaps within your GPU's VRAM budget.
4. **Disk-Backed PSO Release (`pipeline/make.rs`):** Unasked graphics pipelines are compiled once to disk blobs and immediately freed from host RAM — saving **~11.7 GB of system RAM** compared to keeping all ~95,000 PSOs resident!

---

### 2. Is Ray Tracing on by default? What resolution does `series-s` vs `series-x` run at?
- **Ray Tracing:** **Yes!** Hardware Ray Tracing (DXR `Tier 1.1+` via `bvh.rs` / `rt.rs`) is **enabled automatically** in both `series-s` and `series-x` whenever your GPU supports hardware ray tracing.
- **Resolution:**
  - **`series-s.cmd`** outputs a `1920x1080` picture (upscaled via DLSS or FSR from internal render scale, e.g. 720p at Quality or 540p at Performance).
  - **`series-x.cmd`** outputs a `3840x2160` (4K) picture (upscaled via DLSS or FSR from internal render scale, e.g. 1440p at Quality or 1080p at Performance).
  - When you press **`Alt + Enter`** for Borderless Fullscreen, the window stretches cleanly to fill your monitor.

---

### 3. How do I go Fullscreen?
- Press **`Alt + Enter`** at any time in-game to toggle Borderless Fullscreen.
- Or, in Enhanced `larp.exe`, add `$env:LARP_DISPLAY_MODE = 'borderless'` inside `Larp\bin\launch.ps1` to start in Borderless Fullscreen automatically every time.

---

### 4. I don't see `series-s.cmd`, `series-x.cmd`, or `configure.cmd`!
Two possibilities:
1. **Windows hides file extensions by default:** Look for files simply named **`configure`**, **`series-s`**, and **`series-x`** (with gear/command icons) in your `Larp\` folder.
2. **You downloaded only the GitHub source ZIP or standalone `larp.exe`:** GitHub only hosts the open-source `larp` code and `larp.exe` binary. You must extract the base Larp runtime folder first (which contains `configure`, `series-s`, `series-x`, `bin\dlss`, `bin\fsr`, and `bin\shader-replace`), then place the Enhanced `larp.exe` inside **`Larp\bin\`**.

---

### 5. Do I still need NVIDIA Profile Inspector? Why did Profile Inspector not stop my crashes?
- **With Enhanced `larp.exe`:** **No** — just run `& "C:\path\to\Larp\bin\larp.exe" nv-profile --mb 2048` (or `1024` on 8 GB GPUs) once from an **Administrator PowerShell**.
- **Why manual Profile Inspector failed for many people:** Early guides copied from older builds told users to add `victory.exe` in step 10 instead of **`larp.exe`**! Because the executable is named **`larp.exe`**, adding `victory.exe` leaves `larp.exe` at the default 512 MiB heap (our startup `[advisor]` warns you if `larp.exe` is still at 512 MiB).
- **Manual NVIDIA Profile Inspector steps (if using stock `larp.exe`):**
  1. Open `nvidiaProfileInspector.exe`, click **Create new profile** (sun/star icon), name it `larp`.
  2. Enable the **Show unknown settings** filter icon (top bar) so hidden driver hex keys appear.
  3. Find **`0x001ABC0F`** and set it to **`0x80000000`** (2 GB, for 12 GB+ GPUs) or **`0x40000000`** (1 GB, for 8–10 GB GPUs).
  4. Click **Add application to current profile** and select **`Larp\bin\larp.exe`** *(NOT `victory.exe`!)*.
  5. Click **Apply changes** (top right).

---

### 6. Why does my game crash after 5–10 minutes on an 8 GB GPU (e.g., RTX 3070 Laptop / 4060), or have random frame drops while driving?
- **Crashes after 5–10 minutes:**
  1. Verify the NVIDIA shader heap (`0x001ABC0F`) is actually applied to **`larp.exe`** (`& "C:\path\to\Larp\bin\larp.exe" nv-profile` should say `1024 MiB` or `2048 MiB`, not `512 MiB`).
  2. Open `Larp\options.ini` and set **`stream_budget = 2000`** (or `2200`) so streamed textures don't exceed 8 GB VRAM as you drive across the map.
  3. Press **`F10`** in-game and set **Texture Detail** to **`-1`** if VRAM still hits 100%.
  4. On 16 GB RAM PCs, make sure your Windows **Pagefile (Virtual Memory)** is enabled on an SSD (System Managed or 16–32 GB).
- **Stutters / frame drops in new areas:**
  - Ensure the game and `Larp\cache` are on an **NVMe SSD** (not an HDD).
  - After updating GPU drivers, delete `Larp\cache` once so pipelines rebuild cleanly for the new driver.

---

### 7. Copying saves crashed Larp or started a new game from scratch!
- **Started from scratch:** You must copy **both** `saves\` **and** `storage\` into `Larp\data\7952987A\` (so you have `Larp\data\7952987A\saves\` and `Larp\data\7952987A\storage\`), with no extra nested folder.
- **Crashed on launch after copying:** Do **NOT** copy `settings.ini` or `temp\` from Darner/VIctory — only copy the **`saves`** and **`storage`** folders! Delete `Larp\data\7952987A\settings.ini` if you accidentally copied another port's settings file.

---

### 8. Is FitGirl's repack the same as the raw/CyberLeek files? Does `larp` work with both?
Yes — once unpacked, both contain the same Xbox Series `game_scarlett_master.exe` (`b99f876b...`) and `.rpf` files. Just make sure `<game_dir>\data\ttdb\graphics\ttdb_graphics.ttpf` (`34,411,776` bytes) is present and intact (if you paused/resumed your torrent, run a **Force Recheck** in qBittorrent).

---

### 9. Where did the source code come from, and what if I don't trust prebuilt `.exe` files?
- The original `src.zip` (`commit 1c2a608`, `GPL-3.0-or-later`) was published by CNF in Fluxer announcements.
- The [`stock-original`](https://github.com/gamingwithhomie/larp/tree/stock-original) branch is the **exact, unmodified** source archive.
- Every single line added in our Enhanced Fork (`main`) is public and auditable via GitHub commit diffs. If you never run prebuilt `.exe` binaries from the internet (good security practice!), simply install Rust + Visual Studio C++ Build Tools + Windows SDK and run `cargo build --release -p larp` yourself.

---

### 10. `sync_interval = 0` is rejected in `settings.ini`. How do I turn V-Sync off?
`sync_interval` is the title's own V-Sync: how many display refreshes each frame is shown for, `1` to `4` (or `default`). The title has no `0`, so the layer refuses it with `'0' is not a value of sync_interval (default, 1, 2, 3, 4), ignored` in `play.log` and keeps the title's value. The frame rate itself is `frame_rate` (`30`, `40` or `60`, the launcher's **Frame rate**); `sync_interval` only sets it while the title's frame-rate cap is 0. To see what any option takes, look at its comment in `settings.ini` or at the warning `play.log` prints for a value it refuses.

---

### 11. I have Windows 10, or Windows 11 before 24H2. How do I get the faster memory access of Resizable BAR?
On these versions Windows lets the game write straight into the card's memory only with **Developer Mode** on. You need three things:
1. **Resizable BAR** (AMD: **Smart Access Memory**) on in the BIOS, with a card that has it.
2. A **recent graphics driver**.
3. **Developer Mode** on in Windows' settings (the launcher's **Game** page has a button that opens them while it is off). It also lets Windows install apps from outside the Store, so turn it on only if you are fine with that.

Windows 11 **24H2 and later** need no Developer Mode. Without it the game runs as before, only slower on such cards. We have not yet tested this on these older Windows versions ourselves.

---

## Performance, picture quality and crashes on RX 5000 (RDNA 1)

The answers below describe what is known at version 1.0.11. Where an answer
rests on a small number of reports, or on behaviour that has not been
re-measured on the current build, it is marked **[needs verification]**.
Nothing here asks you to accept a worse picture as "the fix": where a setting
trades quality for speed, the cost is stated so you can choose knowingly.

Companion guides: the [user guide](user-guide.md) *(expected path; being
written)*, [troubleshooting and crashes](troubleshooting-and-crashes.md),
the [performance guide](performance.md) *(expected path; being written)* and
[what logs to send](log-submission.md) *(expected path; being written)*.
Until those land, [setup and quickstart](setup-and-quickstart.md) and
[environment variables](environment-variables.md) cover the same ground.

### 12. Why do I only get about 20 fps on an RX 5700 XT? The card is not even busy.
That is the normal result today, not a fault with your PC. Reported base
rates (frame generation off) on a 5700 XT at 1080p output are typically in
the high teens to mid-20s, varying with scene, CPU and internal resolution;
one set of submitted logs had a median near 20 fps and a range of roughly
13–33 fps across configurations. There is no hard 20 fps ceiling — the
spread is real — but nobody should expect a GPU-bound 60 fps.

The reason the card looks idle is that the limit is mostly CPU work in this
layer, not shading. The title was written for a console GPU with mesh
shaders, barycentrics and ray tracing 1.1; an RX 5000 card has none of
those, so the layer translates mesh programs into compute passes plus a
draw of the records they write ("mesh records"), supplies barycentrics
through a geometry stage, and stands in for ray-traced light. Every draw
the title issues therefore costs the CPU far more than it would in a native
PC port: thousands of draws and indirect executions per frame, each with
descriptor binds and bookkeeping. Measurements in the tracker found the
GPU busy only part of an 80–166 ms frame at default settings, and halving
the internal resolution at the same draw count changed frame time by only
about 1 ms — it is per-draw cost, not fill rate. A stronger CPU helps
(weak-cache and older parts are the worst reports, sometimes 13–18 fps even
indoors with VRAM to spare), but even a strong CPU does not remove the
layer's fixed per-frame tax.

What actually helps without touching picture quality: run the current
build (several releases of CPU/VRAM work are already in), let the first
start finish compiling pipelines so later starts use the cache, keep the
game and cache on an SSD, and enable Resizable BAR if your board and card
support it (see question 11). Lowering internal resolution, LOD or texture
detail also raises fps, but those are quality trades, priced in question
20 — they are your choice, not a requirement we are dressing up as a fix.
See the [performance guide](performance.md) *(expected path)* for the
measured breakdown. **[needs verification: re-measure the CPU/GPU split on
1.0.11 across a few CPUs; most tracker numbers predate 1.0.10.]**

### 13. Why do textures, shadows and objects pop in as I move?
Usually because the settings that control how far detail is drawn have
already been turned down — by you, by a launcher profile, or by the layer
giving up texture levels under memory pressure (question 16). In submitted
logs, quality was already cut in almost every run: texture detail one level
down was the most common state, and `lod_scale` 0.5 or 0.25 appeared in
about half. A halved `lod_scale` literally halves the distance at which
detail levels switch, so pop-in closer to the camera is the expected
picture at that setting, not a separate streaming bug. Notably, the issue
tracker contains essentially no pop-in reports as such; the visual
complaints that do recur are lighting correctness (black shadows, flicker,
tint/exposure), which are different problems.

So the honest sequence is: check what `lod_scale`, draw scale and texture
detail actually are in your settings (not what you remember setting — see
question 21 on silently ignored keys), and check the `card memory:` lines
in `play.log` for whether the card is over budget and surrendering texture
levels. Raising LOD/texture back up is the quality-preserving direction,
but it costs draws (CPU) and VRAM respectively, so on a card already over
budget it can trade pop-in for stutter. Freeing VRAM/CPU headroom in the
layer is what would let those settings come back up at the same fps; that
work is ongoing and no release yet promises it. **[needs verification:
whether streaming prioritisation, as opposed to settings and memory
pressure, contributes on current builds.]**

### 14. Why does it stutter — good average fps but bad 1% / 0.1% lows, hitches driving into new areas?
Average fps hides the hitches; the lows are where this layer currently
hurts most. The best-documented stall source is pipeline compilation: when
play reaches a shader combination that was not compiled ahead of time, the
frame can wait for it — reported spikes of 60–175 ms driving into new
areas, and in the worst recorded cases waits over a second, occasionally
several seconds for one shader pair. Recent builds compile and cache far
more up front (at the menu, from a shipped list of pipelines play needs),
and shadow draws bound how long they wait, so a warm cache on the current
build should hitch much less than the 1.0.8/1.0.9-era reports — but the
first visit to an area, a driver update, or a build whose shader translator
changed can still mean new pipelines. Do not delete the cache casually; a
cold cache is the stutteriest state there is.

Other contributors seen in logs: VRAM over budget spilling into shared
(system) memory, which turns texture streaming into paging; frame
generation pacing (question 15), which can make displayed intervals uneven
even when the count looks high; and audio stutter that simply follows frame
drops rather than causing them. If your hitches happen at the same place
every run with a warm cache, that is worth a report with logs (question
22); if they happen once per new area and then stop, that is pipeline
compilation behaving as currently designed. **[needs verification: shipped
pipeline-list miss rate in real play on 6 GB / weak-CPU machines.]**

### 15. Frame generation: why does it feel worse, bunch up, ghost — or silently not run?
Frame generation multiplies displayed frames; it does not make the game
simulate or respond faster, and at a low base rate it can cost more than it
gives. This was measured directly: at a 16–21 fps base, 2× generation
dropped real frames to roughly 10–15 fps and displayed output got worse,
not better. As a rule of thumb from the reports, generation earns its keep
around a 25 fps base and above; at ~15 fps base, 3×/4× mostly manufactures
judder — in submitted logs, MVFG at 3–4× produced 26–45% of displayed
intervals under 8 ms (frames arriving in bunches, then a gap), which feels
like stutter at a high fps counter. Ghosting/smearing on fast camera turns
and while driving is also reported at low base rates. If it feels worse
with generation on, believe your eyes over the counter and try 2× or off;
that is not a quality cut, it is removing generated frames that were
hurting pacing.

Also check it is actually running. In submitted logs, DLSS frame generation
was absent in every run that expected it, and FSR generation requested at
4× ran at 2× — silently. A generator named explicitly (F10 **Frame
generator** row or `LARP_FRAME_GENERATOR`) is not replaced when it fails:
generation then stays off for the run, which is at least predictable. What
ran is in `play.log`; if the log does not say the generator you picked is
active, assume it is not. **[needs verification: current-build behaviour
for each generator on RDNA 1, and whether the launcher warns when the base
rate is too low for the multiplier.]**

### 16. Why is VRAM over budget on an 8 GB card? I thought 8 GB was the target.
It is the target — the layer is developed and tested on an RX 5700 XT
8 GB — and it is still tight, because the title expects a console's 16 GB
of unified memory and the layer keeps its own pools (mesh records, light
store/probes, alias/texture pools, pipeline caches) alongside the title's
streamed content. In submitted logs, sustained over-budget paging happened
on 8 GB cards at native/1440p/Series X settings, not only on 6 GB cards;
the single 6 GB log in that set never paged. So "over budget" is not
proof your card is too small, and a 6 GB card is not automatically doomed —
configuration (output/internal resolution, console mode, stream budget,
texture detail) decides it. The failure mode is usually not an
out-of-memory crash: it is the card spilling into shared system memory,
texture levels being surrendered, and stalls — quality and smoothness
leaking away rather than a clean error.

For a same-quality comparison, keep the console mode unchanged: switching
from Series X to Series S can change the rendered image. Let the
launcher's automatic stream budget do its job before hand-tuning
`stream_budget`, close other VRAM-heavy programs, and restart after
changing upscaler or its mode in F10 — changing upscaler mode mid-session
has been seen in logs to retain/duplicate textures and push usage to
128–174% of budget with fps collapsing and not recovering until restart
(question 19). Texture detail −1 is the common resting state on 8 GB in
reports; −2 and below is a visible quality trade (question 20), sometimes
necessary, never free. A 4 GB card is below what the title needs even at
minimum streaming and will spill and collapse to single-digit fps; that is
a hardware floor, not a setting. **[needs verification: per-pool VRAM
accounting on 1.0.11 so users can see which pool is over.]**

### 17. "Device removed" / `host GPU failure` — what happened, and will it keep happening?
`DXGI_ERROR_DEVICE_REMOVED` (exit `-2005270523`) means the GPU hung or the
driver reset the device; everything after it fails, so the last error in
the log is often a symptom (a texture that could not be created), not the
cause. This class is reduced compared with early builds but not
eliminated: it is one of the largest crash groups in the tracker, across
5700/5700 XT/5500 XT and many versions, with no single settings pattern.
On NVIDIA cards it is usually the 512 MiB shader-heap limit (question 6);
on AMD/RDNA 1 it is a genuine hang class the project is still chasing,
including specific pixel-shader forms that removed the device seconds
after entering the world and are now translated differently by default.

Two things help diagnosis. First, the run after a GPU failure records
device-removed data (DRED) by itself; if the hang was in a mesh program
run as records, that program is learned and left out from the next start —
what it drew is missing there, but the place can be passed — so crashing
at the same spot twice is often followed by a start that gets through.
Second, send the logs (question 22) with your driver version, texture
detail, output resolution, and whether `card memory: full` appears in
`play.log`. What does not help: reinstalling everything, or lowering
settings at random — if a settings change seems to fix it, say which one,
because that is evidence. Note that a GPU hang on this card can occasionally
take Windows down with it; save other work before testing a spot that
hangs. See [troubleshooting and crashes](troubleshooting-and-crashes.md).

### 18. Which upscaler should I use — FSR, DLSS, XeSS, or the title's own?
On RDNA 1 there is no native DLSS (no Tensor cores) and the console's own
FSR 4 does not run here; a Series S configuration picks FidelityFX and
FSR 3.1 answers it, which is the supported default path — keep the three
`amd_fidelityfx_*_dx12.dll` files in place, because without them the
title's own upscaler is taken and loading has been seen never to finish
that way. XeSS is available but only when explicitly asked for
(`LARP_UPSCALER=xess`); it is not chosen for you. "DLSS" on an RX 5000
card means a proxy such as HelixSR running DLSS's network as compute
shaders (not shipped with the layer; you build it yourself), or an injected
proxy in some community setups — reports of it looking better exist, and
so do logs where stacked upscaler/proxy contexts never reached gameplay
and exhausted commit memory in the menu. Treat proxy DLSS as experimental:
if you use it, say so in any report, because it changes what the logs mean.

Whichever you pick, remember question 12: at the same draw count, internal
resolution barely moved frame time in tracker measurements, because the
limit is CPU per-draw cost. Upscaling mainly buys GPU headroom and VRAM,
and its mode (Quality/Balanced/Performance) is a picture-quality choice —
lower internal resolution is softer and less stable in motion, whatever
the fps counter does. Pick the highest mode that keeps VRAM in budget,
change it, then restart (question 19). **[needs verification: same-scene
image-quality and frame-time comparison of FSR 3.1 vs XeSS vs proxy DLSS
on RDNA 1 at matched internal resolution.]**

### 19. I changed upscaler/mode (or TAA, shadows, sync) in F10 and fps collapsed. Why?
Known behaviour, two forms. Changing a setting that rebuilds the frame has
been seen to drop fps hard (11 → 5 in one street) until restart, with the
title running extra passes from then on. Separately, cycling upscaler mode
mid-session has been seen in submitted logs to retain or duplicate
textures: alias pool and total card memory ballooning well past an 8 GB
budget, fps falling from ~20 to ~4–7, and lowering resolution afterwards
not recovering it. The practical rule is simple: change those settings,
then restart the game before judging them. If fps is still collapsed after
a clean restart at the same settings, that is a different bug — report it
with logs from both runs. **[needs verification: whether the retention is
fixed in current builds; the log evidence is recent.]**

### 20. What does each quality setting actually cost? I do not want to trade picture for fps blind.
Honest prices, from reports and logs. None of these is "free performance";
each buys speed or memory with something visible, except where noted.

| Setting | What you gain | What it costs the picture |
|---|---|---|
| Internal resolution / upscaler mode (Quality → Balanced → Performance) | GPU time and VRAM; little fps when CPU-bound (question 12) | Softer image, more shimmer/instability in motion |
| Texture detail −1 / −2 | VRAM headroom; stops spill/surrender churn | Blurry textures up close; −2 is clearly visible. −1 is the common resting state on 8 GB, not a recommendation to go lower |
| `lod_scale` 0.5 / 0.25, draw scale below 100% | Fewer draws — real fps, because draws are the CPU cost | Detail switches and pop-in much closer (question 13); distant objects/grass culled sooner |
| Crowd / traffic density below 100% | Fewer peds/vehicles to simulate, skin and draw | Emptier streets — a world-density change, not just graphics |
| Frame generation 2×–4× | Higher displayed count when base fps is healthy | Ghosting, latency, bunching/judder at low base (question 15); no extra simulation |
| TAA off | Sometimes chosen for sharpness; in logs often simply unchosen/default | Aliasing/shimmer; and note upscalers normally bypass the title's TAA to avoid double temporal filtering |
| Stream budget lower | Caps streamed-texture VRAM | More texture pop-in/late arrival when driving fast; too low starves the title |
| Series X → Series S mode | Much lower VRAM/resolution pressure | 1080p-class output instead of 4K-class (question 2) |

The project's direction is the opposite of this table: recover CPU/VRAM
headroom in the layer so settings can come back up at the same fps. Until
then, anyone telling you a setting is a pure win is leaving out its price.
See the [performance guide](performance.md) *(expected path)*.
**[needs verification: measured fps/VRAM delta per setting, same scene,
on 5700 XT and 5600 XT.]**

### 21. I set options in the .ini / launcher but the game ignores them. Why?
Some keys are silently ignored if the name or value is not one the layer
accepts — submitted logs contained runs with 5, 23 and 34 unknown settings
keys, and in several runs the .ini's end state was not the state actually
played. The log does warn about refused values for some options (question
10), but not every ignored key is announced. Practical checks: use the
exact key names and values from the comments in `settings.ini` and the F10
menu, change one thing at a time, restart, and confirm in `play.log` what
the run actually used before concluding a setting "does nothing" or "fixed
it". Environment variables and command-line options can also override the
file. **[needs verification: a complete list of accepted keys, and whether
unknown keys will be reported in the log/launcher.]**

### 22. What logs should I send with a bug or performance report?
The whole log set from the run that showed the problem, not a screenshot of
the last line. In practice: `Larp\logs\play.log` and
`Larp\data\7952987A\crashes.log`, zipped (the launcher's bug-report log
tool, where present, gathers these), plus five facts the logs may not
state clearly: layer version, GPU and driver version, CPU and RAM, output
resolution and console mode (Series S/X), and the settings that matter
(upscaler and mode, frame generation, texture detail, `lod_scale`/draw
scale, stream budget). For performance, same-scene numbers beat adjectives:
where you were, base fps with generation off, and whether `card memory:
full` appears. For a hang, include the run after the crash too — it carries
the device-removed data (question 17). Do not edit the logs down; the
boring lines at the start (version, card, settings actually applied) are
often the ones that matter. Remove anything personal from paths/usernames
if you wish; nobody needs those. Full instructions:
[what logs to send](log-submission.md) *(expected path; being written)*.

### 23. RDNA 1 vs RDNA 2 — why does an RX 6600/6700 behave differently from my 5700 XT?
RDNA 2 cards have the three features RDNA 1 lacks — mesh shaders,
barycentrics and ray tracing 1.1 — so the layer does not need mesh
records, the geometry-stage barycentrics stand-in, or the ambient-fill
replacement for ray-traced bounce light on them. That removes a large
slice of per-draw CPU work and a whole class of translation bugs. The
contrast shows in logs: one RDNA 2 run dropped exactly 32 indirect
executions per frame with none missing a pipeline, where RDNA 1 gameplay
logs dropped roughly 530–970 per frame plus a few with no pipeline — the
dropped work is mostly the left-out ray-tracing-related executions, which
is expected behaviour on RDNA 1, not your card failing. RDNA 2 is not
immune to the other problems, though: that same run sat over its VRAM
budget in nearly every sample and auto-dropped texture detail, at about
20 fps. VRAM pressure and the title's own costs apply to everyone; the
translation tax is RDNA 1's extra. This branch's first priority remains
RDNA 1 — RDNA 2 working better is a side effect of the hardware, not the
goal. **[needs verification: matched RDNA 1 vs RDNA 2 same-scene numbers
on the current build.]**

### 24. Does it support GCN cards — RX 580/590, Vega?
Not as a supported target. GCN (Polaris RX 470/480/570/580/590, Vega) is
older than RDNA 1 and outside what this branch is tested on; reports from
RX 580s exist in the tracker, and a submitted RX 590 log never got a
D3D12 device at all (no Enhanced Barriers), then sat in a zombie startup
until a copy-back stop — twice. That failure should at least fail fast
with a named message rather than hang, and improving that message is
worthwhile, but it is not the same as promising the game runs. If you try
anyway, you are experimenting: use Series S mode, texture detail down,
a modest stream budget, make sure Windows runs the game on the dedicated
GPU, and send logs (question 22) labelled with the exact card — just do
not expect fixes that require GCN-specific work ahead of RDNA 1, and do
not buy a GCN card for this. The same applies, more so, to integrated
GPUs and 4 GB cards (question 16). **[needs verification: the exact
minimum feature set, stated at startup, so unsupported cards are told
plainly.]**
