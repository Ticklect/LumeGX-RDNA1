# Sending logs that can actually be used

A good report is one zip plus a few lines of context. The zip alone often
cannot say which LumeGX version made it, what PC it ran on, or where in the
game the problem happened — those lines are what turn a log into a fix.

## The 30-second version

1. **Zip before you relaunch.** In the launcher: **Tools → Report a problem**
   (after a crash it also offers this when it next opens). Or run
   `larp.exe zip-logs` from `Larp\bin\`. The zip lands in `Larp\logs\` as
   `larp-logs-<timestamp>.zip`.
2. **Attach the zip** and fill in the template at the bottom of this page:
   version, GPU + driver, CPU, RAM, resolution/upscaler/frame generation,
   where you were, what happened, and after how long.
3. **Check the zip yourself first** if you are posting it publicly (see
   [Privacy](#privacy-what-the-zip-strips-and-what-it-does-not)).

> **Why "before you relaunch" matters:** the launcher starts each session by
> overwriting `logs\play.log` and `logs\play-out.log`, so the session that
> crashed is gone from those files the moment you start the game again.
> `crashes.log` keeps a history, but the detailed log of that run does not
> come back. If you already relaunched, send the zip anyway and say so —
> it is still useful, just less complete.

## What is in the zip

`zip-logs` (and **Report a problem**, which runs it) packs:

| In the zip | What it tells us |
|---|---|
| `logs\play.log` | The last session's main log: settings applied, card memory, warnings, the error at the end |
| `logs\play-out.log` | The same session's standard output (launcher runs) |
| any other `logs\*.log` | e.g. a debug log, if one was made |
| `options.ini`, `controls.ini` | Launcher-level options, if present |
| `data\<title id>\settings.ini` | Your current in-game/F10 settings |
| `data\<title id>\crashes.log` | Crash history (appended over many sessions, newest last) |
| `data\<title id>\temp\*.crash.log` | The game's own crash reports, **newest three only** — older ones rotate out |

Two honest limits to know about:

- **`settings.ini` in the zip is your settings *now*, not necessarily at the
  crash.** If you changed settings after the crash, say what you changed.
- **Old entries in `crashes.log` are from old sessions** (possibly old
  versions and old settings). Note the date, time and timezone of *your*
  crash so the right entry can be matched.

Not in the zip, so add them yourself when they apply:

- **Your LumeGX version and PC specs** — use the template below. The version
  is under **Tools → Updates** ("Installed: v…") and in the `VERSION` file
  in your LumeGX folder. If you built from source, give the commit instead.
- **F10 settings export** (optional but helpful): **Tools → F10 settings →
  Export...**, or in game **F10 → Display → Export settings**. Attach the
  `.ini` it makes. It leaves out folder paths and memory budgets.
- **`data\stalls.log`**, if it exists and your problem was a freeze/hang —
  it is not packed automatically. Check it before sending (see Privacy).

Do **not** send game files, your saves, the whole `cache\` folder, or the
`.dmp` minidump beside the crash reports (tens of MB, and not needed)
unless someone specifically asks.

## Privacy: what the zip strips, and what it does not

The zip is made for public bug reports: in every text file it packs, it
replaces your Windows profile path (`C:\Users\<you>\…` → `C:\Users\<user>\…`,
in any drive's `Users` folder and either slash style) and your computer's
name (`<computer>`). No game files are included.

It cannot strip everything, so check before posting publicly. Still visible
can be:

- folder names that are not your profile — e.g. `D:\Games\<your name>\…`,
  a Discord/GitHub name used as a folder, mod folder names and paths;
- your settings, GPU/CPU model, driver version, timestamps, and process ids
  (in `crashes.log` and in crash-report filenames);
- in the game's crash reports: the mission, script and player position at
  the crash.

**How to check:** extract a copy of the zip somewhere private, open the
files, and search (Ctrl+F) for your Windows username, your computer name,
`Users\`, and any other name you use online. In PowerShell, from the
extracted folder:

```powershell
Get-ChildItem -Recurse -File | Select-String -SimpleMatch 'your-username','your-computer-name'
```

No matches is what you want. If something personal slipped through, do not
post that zip publicly — say so in the report and ask for a private way to
send it. And never hand-zip the raw log files yourself: that skips the
stripping entirely. Always use **Report a problem** / `zip-logs`.

## Capturing a crash or "device removed"

1. Note the **time** (with timezone), **where you were** in the game, and
   **how long the session had run**. Screenshot any error message or exit
   code the launcher shows.
2. Zip the logs **before launching the game again**.
3. For a GPU failure (`host GPU failure` / device removed /
   `DXGI_ERROR_DEVICE_REMOVED`): later launches automatically enable extra
   device-removed markers while the last recorded crash is a host GPU
   failure from the past three days; a clean exit does not erase that record. So after
   zipping, launch once more with the **same settings and route**. If it
   fails again, zip again and send **both** zips, labelled "run 1" and
   "run 2". The second log is usually the one that names the culprit.
   (Do not set `LARP_D3D12_DRED=0`; that turns this off. If a maintainer
   asks you to force it on, it is `LARP_D3D12_DRED=1` in the launcher's
   **Extra** field.)
4. If the **whole PC froze or restarted**, the log may simply stop — that
   is expected, not your fault. After rebooting, zip before launching the
   game, and say: the time, whether the screen froze, went black, or showed
   a driver-reset message, and whether you had to hold the power button.
5. If the game **froze but did not close**, give it a minute (a stall can
   end in the game's own watchdog), then note how long it was frozen and
   whether it recovered. Attach `data\stalls.log` if it exists.

Say whether it happens **every time, sometimes (roughly how many tries), or
once**, and what changed recently: LumeGX update, driver update, new
settings, new mods, first run after clearing `cache\` (the first run
compiles pipelines and is not comparable to later runs).

## Performance reports and A/B tests

"Low FPS" only becomes actionable with a route and a comparison:

- **Same route, same scene.** Pick a short repeatable stretch (same save,
  same street/interior, same direction, similar time of day) and run it the
  same way each time. Note the FPS (F9 overlay) at the same spots, and
  whether the problem is low average FPS, stutter/hitching, or a collapse
  after some minutes.
- **One change at a time.** Change one setting (or one version), restart
  the game, run the same route. Label each zip "A: …" / "B: …" with the
  single difference. Two changes at once proves nothing about either.
- **Restart between tests.** Changing upscaler, frame generation, TAA,
  shadows or sync settings mid-session can itself drop performance and
  raise VRAM use until the game is restarted. Set it, restart, *then*
  measure. For the same reason, do not cycle through upscaler modes during
  a measured run; if you did, say so.
- **Warm up first.** The first run of a new build or after a cache clear
  spends its time compiling pipelines. Do one warm-up run, then measure.
- **Give the session length.** A collapse 20 minutes in (VRAM filling up)
  is a different bug from 15 FPS from the first street. The log's
  `card memory:` lines help, but only if we know which minutes were which
  scene.

## Copy-paste template

```text
LumeGX version:            (Tools > Updates "Installed", or the VERSION file; commit if built from source)
GPU + VRAM:                (e.g. RX 5700 XT 8 GB; laptop/iGPU too, if any)
Driver version:            (e.g. Adrenalin 26.11.2)
CPU / RAM / Windows:       (e.g. Core i3-10105, 16 GB, Windows 11 24H2)
Profile:                   (launcher profile / Series S / Series X / PS5 Pro)
Output resolution:         (e.g. 1920x1080)
Upscaler + mode:           (e.g. FSR Quality, DLSS Balanced, XeSS, native/off; internal res if shown)
Frame generation:          (off, or type + factor, e.g. FSR FG 2x, MVFG 3x)
Other settings changed:    (texture detail, lod_scale, draw distance, shadows,
                            frame-rate cap, stream/card budget, Extra LARP_ vars —
                            or "defaults"; F10 export attached: yes/no)
Mods / overlays / proxies: (mods, OptiScaler/HelixSR, RTSS, Discord/Steam overlay,
                            replaced DLLs — or "none")
What happened:             (crash / freeze / wrong picture / low FPS / stutter;
                            exact error or exit code if shown)
Where + route:             (mission, interior, street/area; what you were doing)
Session length:            (how long from launch to the problem; date, time, timezone)
How often:                 (every time / x of y tries / once)
Changed recently:          (update, driver, settings, mods, cache cleared — or "nothing")
Zip attached:              (made before relaunching: yes/no; run 1 + run 2 for GPU failures)
```

Short is fine — "unknown" is a valid answer for anything you cannot find.
What matters is that version, specs, settings and scene are stated rather
than guessed from the log.
