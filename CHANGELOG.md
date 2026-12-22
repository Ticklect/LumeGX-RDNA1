# Changelog

Changes of this fork (`iceboerg00/larp-amd`) on top of [gamingwithhomie/larp](https://github.com/gamingwithhomie/larp).
The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/).

## [1.0.11] - 2026-12-22

### Achievements

#### Added
- **The game's 55 achievements unlock and are kept on this PC.** The game asks Xbox Live to unlock them; that request is read before it fails offline (`XUserGetTokenAndSignatureAsync`), and written to `achievements.json` beside the saves. Each time a save is loaded the game sends the ones it already has, and how far the counted ones are (26 of 100 vehicles), so both show too.
- **A popup in the game, as a console shows one**: the picture leaps up at the foot of the image, a plate opens from behind it with the name, what it was for and the points, with a sound. Gold and platinum ones have a sound, a frame and colours of their own, and stay longer. It stands over the subtitles, in every window mode, with frame generation too. `LARP_ACHIEVEMENT_SOUND=0` keeps it silent. On the launcher's Achievements page it can be turned off (`LARP_ACHIEVEMENT_POPUP=0`), put in any corner or at the top, clear of the game's map, compass and money (`LARP_ACHIEVEMENT_PLACE`), and made smaller or larger (`LARP_ACHIEVEMENT_SIZE`).
- **An Achievements page in the launcher** (Ctrl+8): how far you are, the points, the date of each, the secret ones hidden until you ask. The names are the official ones in Brazilian Portuguese too. The page is in all the launcher's languages; the achievements' own names and texts are in English, Portuguese and Spanish, and in English in the others.
- **A picture for every achievement**, drawn for this and the same in all three places (the popup, the launcher and Steam): a stencil in a deco frame, printed in the colours of a Vice City evening once earned, in grey before, and a padlock for the secret ones. None is the game's.
- **The game in your Steam library**, one button on that page: a shortcut (`LumeGX Launcher.exe --play`) with the game's own cover, background, logo and icon, so Steam counts the hours. The pictures are fetched for the player from the Microsoft Store's public catalogue (none is in this repository or in a release); a picture the player chose is never replaced. Every other shortcut is kept byte for byte and the file is backed up first (`steam-backup`).
- **The achievements on the game's page in Steam**, in Steam's own card and its "My achievements" window, when Steam is opened from that page. The days played stand beside it (`sessions.json`, kept by the game itself: every run counts, not only the ones started from Steam). It uses Steam's debugging port, on this PC only and only while Steam is open that way; no file of Steam's is changed and no Steam achievement is touched.

The achievements' files and the way into Steam's page follow [Cinder Deck](https://github.com/Doug-metria/cinder-deck) (Apache-2.0).

### In-game menu and meters

#### Added
- **A compact frame meter on F9:** the frame rate, the frame time, a short graph, and the use of the processor (with a bar for each core) and of the graphics card. A second press within 5 seconds shows the full performance panel, the next one hides it. `LARP_PERF_OVERLAY=compact` (F10: start option "Compact") shows it from the start. Processor and card use are the whole PC's, as in Task Manager.
- **The mouse works in the F10 menu** (new look): point at a row and press its arrows, switch or value; the wheel scrolls, the right button goes back.
- **Vignette, film grain and lens flares can be turned off** (F10 > Picture > Effects), taken from Larp-Navi (DrinkYourKoolAid, gamingwithhomie). For game build 1.0.2.1; film grain and lens flares are not yet confirmed in the game.
- **Restore starting values and Restore built-in defaults** in F10, each asking for a second press. The first puts back what this session started with. Key bindings, the menu's looks and the shader heap are not touched.
- **Start options that wait for a restart** are marked as such.

#### Changed
- **F10 opens in the new look** unless the classic panel was chosen. It has the launcher's colours and five tabs: Picture, Performance, Controls, Advanced and More. Values are in plain words, off and on are switches, and options that do nothing as things stand are not shown (they stay in `settings.ini` and the classic panel).
- **Texture sharpness** (`manual_mip_bias`) moved from the untested options to Picture.
- **The window's title and the F10 menu say LumeGX** in place of larp.

#### Fixed
- **F10 and the on-screen panels at small and large outputs** (720p to 4K, 16:10, 21:9, 4:3): texts no longer overlap at the large text sizes, and the corner panels fit a small output and grow with a large one.

### Picture

#### Fixed
- **Photos taken with the phone's camera** no longer come out black or partly destroyed. Photos already saved damaged stay as they are.
- **Black squares in sunlight** (found by frizzynero, Whiskey).
- **Far street lamps** light the street, the mist and the water again (found by PandaChanMan).
- **Black pixels that come and go on light hair:** the hair's shaders keep the console's rule for zero times infinity, as in AURIX RX.
- **Far vegetation and other distant textures** have the sharpness the game asks for.
- **Ray tracing on AMD cards** no longer reads a moving shape while it is being written.
- **The game no longer freezes and closes when a graphics setting is changed in its menu** without ray tracing.
- **"Global illumination quality" at low or ultra** without ray tracing: no more haze and glaring windows at low, or a burnt golden picture at ultra. The lighting follows the game's own grid at every quality, also after ultra.
- **Dark streaks under and behind moving vehicles** in the shade of buildings, without ray tracing. `LARP_PROBE_OCC_OWN=0`, `LARP_PROBE_OCC_BODIES=1` and `LARP_PROBE_FILL_FAR=0` bring them back.
- **A room's light no longer swings with the camera** as much, most in rooms with windows, without ray tracing. A room still settles a little while it is first looked round. `LARP_PROBE_ROOM_PLACES=0`: as before.
- **The light at night no longer jumps** with single street lamps and headlights as the camera turns, without ray tracing (`LARP_PROBE_STEADY_LEVEL=0`, `LARP_PROBE_LAMP_OUTLIER=0`: as before).
- **Reflections at "Global illumination quality" ultra:** no lines every 8 pixels, and none that stay behind (by zeldapkmn, MarkPorohnja, sov87, aqu1nex and Nerr).

### Input

#### Fixed
- **Every key press, click and wheel notch reaches the game**, however short it is and however long a frame takes (from larpcity/larp). After Alt+Tab the first mouse move over the window takes the mouse back.

### Launcher

#### Added
- **The game on your Discord profile, with nothing to set up** (`LARP_DISCORD=1`): while you play, Discord shows Grand Theft Auto VI with its icon and the time played; with only the launcher open it shows LumeGX. It comes by itself when the game starts, comes back a few seconds after Discord is opened or restarts, and goes away when they close. A switch on the Game page turns it off, and Reset leaves it off. The game's window is then called Grand Theft Auto VI, without the frame rate (F9 shows it). Discord's own panel above your name, which only you see, still needs the game added once under its Registered Games, while the game runs.
- **Console and Profile are two choices**, in Quick settings on Home. Console is how the game looks: Series S, Series X, or PS5 Pro, the graphics preset of that name in the game's own files (`--console ps5-pro`; found by Hufflez, by way of PengVIn). Profile is how fast it runs: Optimized, Balanced or High Quality, in place of the three upscaler presets. A profile sets the upscaler, the frame-rate cap, textures, draw distance, people and traffic, and simple lighting; Custom shows when the values match none. See `docs/launcher-profiles.md`.
- **Draw distance, pedestrians and traffic** as launcher settings (default: what F10 has).
- **Recommend for this PC** picks a profile by the card, processor, RAM and screen, says why, and applies it only when asked.
- **A check of the settings files**, for players who bring files from another build: once per start, and with the "Check settings files" button. It lists what this build does not take and offers to clean it up, to reset to defaults or to leave it. The old files are kept. Also as `larp settings check`, `clean` and `reset`.
- **A line on the Game page where Windows' Developer Mode is needed** for the faster memory access of Resizable BAR (Windows before 24H2), with a button to Windows' page for it. See `docs/faq.md`.
- **Updates that are safer to take** (launcher 3.1.1): a download can be cancelled until files start to move, the game does not start while they are moved, installing the same version again repairs a damaged folder, and a version can be skipped. A later package may bring new files; the player's own are left alone.
- **Install updates by itself on opening**, a switch, off by default.
- **Automated logs in every build** (by icy): the launcher asks whether the logs may be sent after a session. Nothing is sent without a yes, the Windows user and computer names are taken out, and the project's intake keeps them up to 90 days. The switch is on the Tools page.

#### Changed
- **The menu's music is one song**, "Last Exit Before Dawn" (made with Google's AI), in place of the four before it.
- **The launcher no longer looks for a release of its own** (by icy): it comes with every update of the game. The empty "Vista Community" block is gone.
- **Release notes** are shown as text, without their Markdown marks.
- **Starts wait at the menu only for the pipelines play needs**; the rest are made beside the game. "Make every pipeline at the menu" still waits for all; it is off now, also where an earlier launcher had saved it as on.
- **Recording threads** have an Auto choice, the default. A 5 saved by an earlier version becomes Auto, since it was saved whether chosen or not; choose five again if you want it. 6, 7 and 8 are kept.
- **Pipeline wait per frame** has an Automatic choice, the default: for now every draw waits, as with Off.

#### Fixed
- **The Game page no longer freezes the window** with a large shader cache: Status says whether there is one, without its size.
- **A held Enter** answered every question in a row and could end the running game; Enter during the intro started it.
- **A helper of the launcher** could count as the running game, most with two launchers open.
- **The DualSense adaptive triggers** can be turned off: the switch did nothing with a DualSense connected.

#### Removed
- **The mesh draw batch** on the Advanced page: 128, the default, stays. `LARP_MESH_RECORDS_BATCH` still sets it.

### Speed

#### Added
- **Large cards get more memory for streamed textures** with `--stream-budget auto`: up to the game's own 3977 MB as a Series S (from 12 GB cards on) and 6236 MB as a Series X or PS5 Pro (from about 18 GB). Cards of up to 11 GB keep what they had.
- **GPU upload heaps on Windows before 24H2**, with Developer Mode on (`LARP_UPLOAD_HEAPS_OPT_IN=0` turns it off). Not yet tested on these Windows versions.
- **`LARP_PIPELINE_WAIT_MS=auto`** (off by default): where the graphics driver compiles slowly, an object is left out for a few frames until its pipeline is made, instead of freezing the picture.
- **`LARP_STUTTER`** (off by default): counts late frames in the log and says what the layer was doing in them.

#### Changed
- **Shorter first starts:** the pipelines that take the driver longest are made first, two that took AMD's compiler over a minute each now take a fraction of a second, a list of the pipelines play needs ships with the build, and variants for fading objects are made only where they were needed before (`LARP_QUAD_PRELOAD=targets`: all of them, as before).
- **Shorter loading:** the game's own reads of its archives go through Windows' file cache (`LARP_ARCHIVE_CACHE=0`: as before). Idea from Darner (aidanthehorrible).
- **Less memory in use:** compiled shader code is let go once the start's pipelines are made, some 650 to 850 MB. The idea is clancy-larp's.
- **Recording threads by the PC's processors:** six with 12 logical processors or fewer, eight with more, in place of the game's five (`LARP_SUBRENDER_WORKERS`).
- **The game's async compute is off by default.** It can be turned on with five recording threads (`LARP_ASYNC_COMPUTE=1`).
- **Streamed textures are made ahead of the frame that shows them** (`LARP_MIPS_PRECREATE=0`: as before). The way is larp-more-better's.
- **DirectStorage on more than 12 logical processors:** 12 workers below normal priority, so that loading leaves processors to the game. `LARP_DSTORAGE_WORKERS` still sets any count.
- **On 16 to 23 logical processors, short command lists are recorded by the game's own threads**, for more even frames (`LARP_LIST_THIN_SHARE`, `LARP_LIST_THIN_BOOST`).
- **RX 5000 cards draw world geometry without a geometry shader step** however the game is started (`LARP_RECORDS_CORNER_WEIGHTS=0` turns it off).
- **Cheaper mirror rays** on cards without ray queries; the picture is the same.
- **Shaders in the cache are no longer decoded at a start.** This update translates all shaders once more, in the background; later updates do so only where a shader's output changed (RX 9000 and RX 5000 cards).

#### Fixed
- **Freezes in play after a graphics driver update, or when the driver's shader cache was cleared** (AMD): the start notices it and makes the lost pipelines again. To look at a few is larp-amd's idea.

### Stability

#### Changed
- **Cards under 10 GB lose less memory to nearly empty blocks** of streamed textures (`LARP_SMALL_HEAPS`).
- **Buffers for reading back from the card are released** when they have been idle for a few seconds.

#### Fixed
- **Lost graphics device on an RX 5700 XT:** copies back into depth textures are made at once again (`LARP_TWIN_LATE=1`: as before), and command lists with nothing in them are not sent to the card.
- **A texture is never read as a constant buffer** by programs that pick buffers from the view heap (a page fault on AMD cards), and aliasing barriers the driver refuses are not sent.

### Sound

#### Changed
- **Voices, music and calls are decoded on threads of the layer** (`LARP_OPUS_THREADS=0`: as before), and the reverb of speakers, TVs and phone calls takes about half to a fifth of the time: against sound that breaks up when the processor is busy (issue #182).

#### Fixed
- **Clicks where one sound goes on from another** (XMA): loud ones were cut at full scale at the seam. What is carried over also no longer runs past the end of the game's own buffer. Both found in larp (smacket, s3lverd).
- **The end of a call's or a radio's sound** no longer has a made-up stretch after it.

### Switches

#### Removed
- **On for good:** `LARP_SHADER_CACHE_FACTS`, `LARP_MIRROR_EXIT_FIRST`.
- **Experiments that were off, taken out with their code:** `LARP_TEXTURE_SUBMIT`, `LARP_PLANE_VIEWS_HELD`, `LARP_PIPELINE_SELECTIVE`, `LARP_INDIRECT_CLAMP`, `LARP_SHADER_CACHE_REFUSALS`, `LARP_SMALL_CULL_ALTERNATE`, `LARP_ANTILAG2_ALTERNATE`, `LARP_STREAM_REFUSAL_WAIT`. Setting one does nothing now.

## [1.0.10] - 2026-12-21

The stable release of the work in 1.0.9-beta1 and 1.0.9-beta2 below, with the new launcher.

### Launcher

#### Added
- **A front page that moves**, an intro, sound (four songs with a switch and a volume in the footer, both remembered), new icons and a 100% / 125% scale button.
- **Ten languages**, each with its flag.
- **Report a problem** without a crash: the logs' zip is much smaller, has the Windows user and computer names taken out, goes on the clipboard, and the form opens filled in. A fetched DLL replaced by another build is named in it.
- **Automated logs**, only in a build that names a log intake (`LUMEGX_LOGS_URL`): nothing is sent until the player says yes, and the card that asks comes back until it is answered.

#### Fixed
- **PLAY** no longer crashes the launcher on an accented line in the game's settings.
- **A settings file** is never left empty by a crash or a power cut, and a `controls.ini` saved as ANSI or Unicode is kept instead of wiped.
- **DLSS and frame generation on AMD:** a leftover NVIDIA DLL no longer overrides HelixSR, only cards that are in the PC now count, and DLSS frame generation runs as FSR 2x or on motion vectors.
- **FSR 3x and 4x** picked in F10 are no longer written back over.
- **A dead connection** gives up in seconds, clearing the shader cache no longer freezes the window, and the 80 MB each game update left behind are removed.

#### Changed
- **LUMEGX** stands on the front page in place of the game's name.

#### Removed
- **The Lab**, with a way home for Lab saves.

## [1.0.9-beta2] - 2026-12-18

### Speed

#### Changed
- **Card memory the CPU maps is used again where the host has it** (Resizable BAR on, a recent driver): `LARP_GPU_UPLOAD_HEAPS` and `LARP_FED_MAPPED` are `auto` when not set, as in 1.0.8; `0` keeps the copies through the copy queue. On an RX 5700 XT with a six-core CPU: 39.5 to 35.9 ms a frame in a city scene.
- **Written-down command lists start at 16 processors** (`LARP_LIST_THIN`, `auto`; from 12 before): on a six-core CPU of 12 threads the title's own recording was faster, about 1 ms a frame in a city scene (2 ms where the view is still). `LARP_LIST_THIN=1` keeps them.

#### Added
- **Mirror rays stop looking for openings once one is crossed** (`LARP_MIRROR_EXIT_FIRST=1`, off when not set): in the reflections' exits of our screen-probe pass, a ray that has crossed an opening makes no more frame searches, and still looks for the hit that would undo the crossing; the exits are the same.

### Stability on weaker PCs

#### Fixed
- **Commit refused at the commit limit** (`LARP_COMMIT_RETRY`, `0` leaves it out): a commit Windows refuses while the page file grows is asked again (up to 12 asks in 10 s) before the title sees a failure.
- **Runs ended at the commit limit while the layer still held caches** (`LARP_COMMIT_PRESSURE`, `auto`; `0` leaves the caches as they were): with under 2 GiB of Windows' commit left, kept mip textures are held to 256 MB, empty heaps of placed buffers are released, host copies of title memory go after 2 s idle and idle upload memory goes at once; under 1 GiB no mip texture is kept. The critical cut lifts over 1.5 GiB left, the others over 3 GiB. Not under Wine by default.
- **DirectStorage read refused for system resources** (error 1450): the read is halved, then retried after short waits, within 500 ms; any other error fails at once, as before.
- **A panic on a DirectStorage worker or the texture thread** fails that request or texture alone, instead of leaving its queue waiting forever.
- **Direct dispatches** are cut to D3D12's 65,535 groups a dimension (said once).
- **Pipeline workers** get 8 MiB of stack (the translator's structuring recurses deeply on some programs).
- **Start-up on Visual C++ runtimes older than 14.40:** the allocator's mutex is built at run time (`_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR`); a full texture heap now says so at once.
- **A card budget of 0** is no reading, so it never counts as a full card.
- **The null-view zeros buffer** is tried again (at most once a second) after a failure.
- **EcoQoS:** the process opts out of speed throttling on Windows 11.
- **Copy queue on AMD** (`LARP_COPY_ENHANCED_BARRIER`, `1` brings the old way back): overlapping uploads are sent as separate submissions instead of one list behind a global barrier, which AMD's driver can hang on (0x887A0006).
- **An empty pool of the title's 48-byte records** no longer leads to a write at address 0 when a record is rebuilt (crash at `+0x4f3fc13`); said once and at each doubling.
- **A shader making that waits for upload room** is woken when a copy is given up, instead of sleeping a full second.
- **A heap the card refuses for want of memory** is asked for again a second later, instead of never for the rest of the run.
- **A wait for the card that lasts past 5 s** feeds the title's watchdog for up to 60 s more (`LARP_CARD_WAIT_FEED`, `0` leaves it out): one long submission on a card at its memory budget no longer lets the title's 30 s watchdog end a run that would have gone on.
- **Ray tracing's stand-in top level** holds one instance no ray reaches instead of none (`LARP_RT_EMPTY_TOP`, `0` for the old one): a top level of no instances hung RDNA 2 cards on the way into the world.
- **Readback uploads** can be taken as one snapshot no landing ran through (`LARP_READBACK_SNAPSHOT=1`, off), and the depth planes' view slots held by their lists (`LARP_PLANE_VIEWS_HELD=1`, off); the ring's writes into a slot still in use are said in the log.
- **Stutter with the streamed memory pool full:** a thread refused more than 16 times in a row, with nothing given back in between, yields its core after each try instead of retrying at full speed; a placement heap let go, and the zeroing of a mip read, happen after the locks other threads wait on.
- **Audio threads beside the raised recording threads** (`LARP_AUDIO_WITH_RECORDERS=1`, off): where `LARP_FRAME_THREADS=record` raises recording threads to highest (12 logical processors or more), the XMA decoder, above normal until now, and the title's mixer go to at least highest with them; for audio jitter on six-core CPUs since 1.0.9-beta1.
- **A wait that a release wakes** after more than 64 refused streamed-memory hand-outs in a row (`LARP_STREAM_REFUSAL_WAIT=1`, off): the thread waits until a map is given back, at most 1 ms, out of the pager's lock, instead of taking it again at once.

#### Changed
- **Stream budget by the card's memory** (`--stream-budget auto`, what `play-rx5700xt.cmd` passes when `LARP_STREAM_BUDGET` is not set): 3000 MB on a card of 8 GB or more, as before, 2000 on 6 GB, 1500 below; said once in the log. A number on the command line or in the settings menu wins.
- **Pipeline workers** are capped by installed memory: 4 at 16 GB, 6 at 24 GB, 12 at 32 GB (`LARP_PRELOAD_THREADS` still sets any count).
- **DirectStorage workers:** 4 at most on 12 logical processors or fewer, also without the launcher (`LARP_DSTORAGE_WORKERS` still sets any count).
- **Kept texture mip levels:** 512 MB at most on cards with a budget of 8.5 GB or less, the system's or a lower `--card-budget` (`LARP_KEPT_MIPS_MB` still sets any cap); said once when it applies.
- **Worker counts by processor** (pipeline and DirectStorage workers) go by the processors the process may run on, its affinity mask, not the machine's: a launch bound to 8 of 32 processors started 32 storage and 24 pipeline workers on those 8.
- **In the world, a frame's wait for compute pipelines not made yet** can be capped (`LARP_LASTING_LIVE_WAIT_MS`, off): for AMD cards whose compiler froze the world 0.5 to 4.5 s on some programs; culling and lighting programs keep the full wait.
- **Smaller card heaps for placed buffers on small cards** (`LARP_SMALL_HEAPS`, `auto`): 32 MB instead of 128 MB where the card's budget is under 10 GiB, so a heap held by a few long-lived buffers strands less of the card; `0` keeps 128 MB, `1` takes 32 MB on any card. The `card memory:` line counts the heaps made and released.
- **The card's memory reserved for the process on small cards** (`LARP_VRAM_RESERVE`, `auto`): where the card's budget is under 10 GiB, the layer's budget is reserved with the system, which tells the system to keep that much of the card for the title and move its memory to the PC's last, against frames that stay slower after a moment past the budget; `0` reserves nothing, `1` reserves on any card. A refused reservation is said once and changes nothing else.

### AMD shader compiler

#### Added
- **Branches on a negated condition** are rewritten on AMD cards (`LARP_AMD_BRANCHES=0` turns it off): a branch on `not c` branches on `c` with its two destinations exchanged, since AMD's Windows driver compiler can take the wrong side of such a branch. Every translated shader on an AMD host; other hosts translate as before. Part of the shader cache key, so AMD hosts translate the shaders again once.
### Upscaling and frame generation

#### Added
- **Frame generation from the title's motion vectors** (2x to 4x, any card; `LARP_FRAME_GENERATOR=mvfg`, the menu's Frame generator row, the launcher): the launcher offered it before with nothing behind it.
- **Intel XeSS upscaling on any card** (`LARP_UPSCALER=xess`, the menu's Upscaler row, the launcher once `libxess.dll` is fetched into `xess\`).
- **HelixSR's FSR 4 as an FSR choice in the launcher**, once its Get it button has put it beside AMD's files.
- **DLSS frame generation 3x and 4x** in the launcher, on NVIDIA cards (lowered by the layer where the card does less).

#### Fixed
- **XeSS frame generation:** failed calls are said in the log, warnings are not taken for failures, present ids start at 1, depth is tagged at its own size, and the panel no longer keeps a multiplier that stopped. The performance panel shows motion-vector frame generation as frame generation.

### Launcher

#### Changed
- **Recording threads** are a slider from 5 to 8 (`LARP_SUBRENDER_WORKERS`, 5 by default, 8 for CPUs that can take it); **mesh batch** 128 by default (the layer's own, nothing sent); the **streaming budget** is `auto` for new profiles (`--stream-budget auto`, by the card's memory; a saved choice is kept), with a 3500 MB choice; **sharpening** 0.2 by default. The **Simple lighting** switch takes the place of the interior lighting one; the variables it set (`LARP_AMBIENT_DAYLIGHT`, `LARP_AMBIENT_ROOMS`) had no effect on this layer, so the light and exposure are as before.
- **Make every pipeline at the menu** is on by default and on a Reset, as in the one-click profile (`LARP_PIPELINE_HOLD=all`); off makes only the pipelines earlier runs drew at the menu (`drawn`).
- **Simple lighting** says it is for cards running without ray tracing; with ray queries `LARP_SCREEN_PROBES_LIGHT` now does nothing in the layer.
- The storage workers and the pipeline background workers are the layer's own choice: `LARP_DSTORAGE_WORKERS` and `LARP_PIPELINE_BACKGROUND_THREADS` are no longer sent (the extra variables still set them).

#### Fixed
- **Reuse mesh state** and **Defer mesh pipelines** off now turn their feature off (`LARP_MESH_SKIP_BINDS=0`, `LARP_MESH_DEFER_PIPELINE=0`); before, off sent nothing and the layer kept both on. The Lab's plain baseline is now really plain.
- The audio note says what **Automatic** does: off.

#### Removed
- The **Skip the intro movie** switch (`LARP_SKIP_INTRO`: nothing in the layer read it), the `LARP_MESH_REUSE_ARGS` the mesh switch also sent (no reader), the unused keys `hdr`, `screen_size`, `metrics`, `ui_language`, `last_tab` (an older `launcher.ini` with them loads as before, and they are left out at the next save), 24 unused launcher texts, three unused menu texts in every locale, and the rows of 28 variables nothing reads from the variables reference.

### Lighting without ray tracing

#### Fixed
- **Dark copies of a vehicle's or a figure's outline trailing behind it in shade** (`LARP_PROBE_HISTORY_FILL`, on; `0` leaves it out), on cards without ray tracing: the screen probes' resolve starts a pixel's light history afresh where a moving body uncovers the ground, and until that ground caught up with the ground beside it each frame's uncovered strip stood out as a darker copy of the body's outline, a row of them behind a vehicle. Right behind the resolve, ground whose history is clearly shorter than that of ground beside it at its depth now takes that ground's light and its history's length. Settled ground and the bodies themselves are not written. A thin streak can remain behind fast cars.
- **Shadows flashing for a frame on cards without mesh shaders** (20/12/2026): mesh draws gathered into a batch could be overtaken by a barrier, clear, copy or resolve the title recorded after them, so a shadow map could be copied or read before its draws had run and a dark shadow crossed walls and floors for one frame. Commands recorded straight to the host list now send the gathered mesh draws first.
- **A curtained room by day** (`LARP_PROBE_OPENING_PLANE`, `0` leaves it out): a window or door the occupancy grid shows covered at its own plane (most of 3 x 3 points over its face solid just inside it: a curtain, a blind, a shut door) no longer lights the room as an open opening; half covered or less, it stays open. Openings under 1 m across are not tested. `LARP_PROBE_OPENING_LOG=1` says each opening's points shut in the log.

#### Added
- **The phone's screen and other adaptive screens follow the room's light without ray tracing; rooms keep their off-screen light** (`LARP_PROBE_WORLD_CACHE`, on; `0` or `off` leaves it out): without ray queries the title's world light cache holds only a few sky-lit probes, so the phone's screen (an adaptive emitter that reads it at its own place) fell to its floor indoors. A store of ours, laid out as the title's cache window, now takes our probes' light on screen inside a room (blended in at a tenth a frame) and keeps it at its place in the world for 30 s off screen. Our probes' rays inside that reach nothing on screen read it in place of the room's level (without the openings' fill, and leaving the room only by an opening), and every frame each adaptive emitter inside gets the W the title's own curve gives the store's light round its place (the room's mean where the store holds none). The title's cache is not written. `LARP_PROBE_WORLD_CACHE_LOG=1` says once a second what the store holds and answered; `LARP_PROBE_TERMS_LOG=1` logs once a second the probes' light inside split by term (both off when not set).
- **Simple lighting** (`LARP_SCREEN_PROBES_LIGHT=simple`, the launcher's **Simple lighting** switch; off when not set): on cards without ray tracing, each screen probe is lit softly by a coarse grid of last frame's picture in place of the probes' trace and the lighting set. The light store stays on with it, so the phone's screen still follows the room's light.
- **The phone screen's gain rule is gone** (`LARP_PHONE_SCREEN`, 1.0.8): the screen path of `909d7b7af414d9e0` (the phone's and the TV's program) is the title's code again; the store above gives the phone its brightness. With the store off there is no phone correction at all.
- **A light score in the log** (`LARP_LIGHT_SCORE=1`, off when not set), with ray tracing or without: once a second the luminance medians of the lit scene and of the final gather's diffuse light (left third and whole frame), the exposure texel, k, and each adaptive emitter's selector, base, W and the light the store gave it, read from the title's own programs, to set beside the ray-traced picture's numbers without a capture.

### Rendering

#### Fixed
- **Ray-traced replacement shaders read a hit only once they know there is one:** thirteen of our ray query replacements read the committed hit's instance, geometry, primitive, face and barycentrics before testing for a hit, and dropped a miss's values afterwards; D3D12 leaves those reads undefined on a miss, and a card may remove the device on one. The reads now sit in a branch on the hit, with the miss's values set before it, so the picture is unchanged. Only hosts with ray queries run these programs.
- **Distant windows at night flickering or missing:** the compute pass that culls the distant windows' lit cards writes the visibility list and the draw arguments the window draws read, and nothing ordered those writes before the draws. Each of its dispatches, direct or indirect, is now followed by a barrier from its writes to everything after (one a culling dispatch).
- **Shadow casters missing from far cascades:** with a pipeline wait budget (`LARP_PIPELINE_WAIT_MS`), or on a title build whose watchdog is not known, a shadow-map draw whose pipeline was still being made was dropped; the far sun cascades and cached lamp shadows are drawn once and kept, so the caster stayed missing until the map was drawn again. Such draws now wait for a worker to make their pipeline, up to 250 ms a frame for all of them together, and are dropped as before past that; the waits are counted in the "host pipelines: all made" line. Where every draw already waits for its pipeline (the default for the known build), nothing changes.

## [1.0.9-beta1] - 2026-12-18

### RX 5700 XT (SonicRaT)

#### Added
- **Lighting without ray tracing** (18/12/2026): on cards without ray tracing, or with `LARP_RAY_QUERIES=0`, the screen probes are lit by a pass of our own from the scene on screen, the title's lamps, its sky cube and the room's openings, so rooms, windows and covered streets keep their indirect light; floors before a door or window reflect what is seen through it. On by default; `LARP_LIGHT_SET=0` turns it off (`docs/lighting-set.md`).
- **Screen-space reflections of opaque surfaces kept without ray tracing** (18/12/2026), as the lighting set was played (`LARP_SSR=0` leaves them out).

#### Changed
- **Terrain glint lighting replaced** (16/12/2026): our own form of `60aa3af524b8e3d4` (about 0.9 ms less in the city at 1440p).
- **Depth copies back made late** (16/12/2026): a copy of a twin back into its depth texture waits for the first command that names the texture, and is left out where that command ends what it holds (`LARP_TWIN_LATE`, on).
- **Stream budget 3000 MB** in `play-rx5700xt.cmd`: at 2500 MB the title's streaming pool stayed full outdoors and its texture loads waited for seconds.
- **Local shadow hold** (16/12/2026): a local light that got a shadow-map slot keeps first rank for 1 s while it stays in view, so lights near the title's cap stop trading slots (`LARP_SHADOW_HOLD`, `0` for the title's own choice).
- **Recording cost** (16/12/2026): draws and dispatches are counted on each list and added up when it closes, and a mesh dispatch asks the list for no interface.
- **Command recording and submission made cheaper** (18/12/2026), on by default, each switch `0` to turn it off (`docs/environment-variables.md`):
  - recording: record reads wake on their writer (`LARP_RECORD_WAIT`), the fed heap held once a list (`LARP_FED_ONCE`), placed textures kept per thread (`LARP_PLACED_KEPT`), memory asked for ahead (`LARP_READ_AHEAD`), packed table words (`LARP_LIST_WORDS_PACKED`), host lists opened at their first command (`LARP_LIST_OPEN_LATE`), the heap pass under one lock (`LARP_HEAP_PASS_BATCH`, `old`), the per-list bind filter (`LARP_BIND_HEAD`, `old`), recording threads at the job threads' priority (`LARP_FRAME_THREADS`, `off`);
  - descriptor tables: persistent lists shared (`LARP_TABLE_SHARED`), revisions reused (`LARP_TABLE_REVISION`), one read of each record (`LARP_BIND_SNAPSHOT`), published slots for transient tables (`LARP_TABLE_PUBLISHED`), lists published once and bound by offset (`LARP_TABLE_DIRECT`), access work owed again by class and group (`LARP_ACCESS_GPU_WRITE_ONCE`, `LARP_ACCESS_CLASSES`, `LARP_ACCESS_GROUPS`);
  - written-down lists recorded by the layer's own threads (`LARP_LIST_THIN`, `auto`: from 12 processors), their arguments in pages (`LARP_LIST_THIN_PAGES`), the submitting thread records queued lists before it waits (`LARP_SETTLE_HELP`);
  - submissions: freed slots and lingering slots walked once (`LARP_SUBMIT_SLOTFREE_CURSOR`, `LARP_SUBMIT_LINGER_ORDERED`), mip copies with the sends ahead (`LARP_SUBMIT_MIPS_AHEAD`), finished objects let go by submission (`LARP_SUBMIT_BURY_INPLACE`), the fed heap's copies as one pass on the card (`LARP_FEED_SCATTER`), large uploads from kept buffers (`LARP_FEED_BIG_RING`);
  - no ray-tracing structures are built while the host's ray queries are off (`LARP_RT_STRUCTURES`, `1` builds them).
  - uploads go through the copy queue on every card, as the set was played: buffers and the fed heap in card memory the CPU maps only where asked for (`LARP_GPU_UPLOAD_HEAPS`, `LARP_FED_MAPPED`: `auto` or `1`).
- **The title keeps its own five recording threads by default** (18/12/2026): more turn its async compute off; `LARP_SUBRENDER_WORKERS=6..8` or `auto` asks for more.

#### Fixed
- **Crash in AMD's shader compiler on RX 9000 cards** (`amdxc64.dll`, exit `-1073741819` while pipelines are made): the translator no longer makes the forms it faults on, and a pipeline it still faults on is left out and named in the log (`LARP_COMPILER_GUARD`).
- **Local shadow rays left out without ray tracing** (16/12/2026): `CS_TraceShadowRays_Checkerboard` rewrote blocks of the shadow masks from rays that all miss, so lamp shadows flickered with the camera (`LARP_SHADOW_RAYS=1` keeps it).
- **White spots from openings** (16/12/2026): screen-probe rays leave through an opening only once they reach its frame, and are held like bright hits (`LARP_PROBE_EXIT_FRAME`, `LARP_PROBE_EXIT_CAP`).
- **Thick 3D texture layout** (16/12/2026): each depth slab holds its whole mip chain, as AMD's addressing places it (`LARP_THICK_SLAB_CHAINS`).
- **Sun cascade sampling** (16/12/2026): the min/max pyramid's point samples no longer read a neighbouring texel at some sizes (`LARP_CASCADE_POINT`).
- **Upscaler exposure guard**: a pre-exposure that is not finite or not above 0 goes as 1 (`LARP_EXPOSURE_GUARD`).

## [1.0.8] - 2026-12-15

Stable release of the 1.0.8 betas with SonicRaT's RX 5700 XT work (LumeGX-RDNA1 #45).

- Launcher: LumeGX Vista Community 3.1.0 by dgm21, as in beta.3.
- GPU layer: the mesh batches, argument reuse, skipped binds and deferred pipelines of #45 take the place of the betas' own;
  the betas' `LARP_MESH_REUSE_ARGS`, `LARP_MESH_GROUP_DRAWS`, `LARP_MESH_SCALAR`, `LARP_MESH_REUSE_CLAMP` and
  `LARP_MESH_LOCAL_COUNTERS` are gone.
- Interior light: the screen-probe light of #45 takes the place of the betas' daylight profile (`LARP_AMBIENT_DAYLIGHT`,
  `LARP_AMBIENT_ROOMS`, contact shadows, glow and reflection of the fill), which no longer does anything.
- Kept from the betas: DirectStorage failures name their file (#14), texture submit drain, submit gaps, thread CPU
  timings, Anti-Lag 2 and small-cull alternation, the 16 GB profile.

### From #45 (SonicRaT)

#### Changed
- **Phone screen lit** (15/12/2026): the screen path of `909d7b7af414d9e0` (material 24) follows the frame's exposure where the title's colour does not already, so the phone reads indoors, outdoors and in cutscenes (`LARP_PHONE_SCREEN` 1, 2 or 4, default 2; `0` keeps the title's code, black without ray tracing). Its lamp path is left as the title's; the setting keys only that program's cache entry.
- **Composite replaced** (15/12/2026): our own form of `6318f669e4f17d65` (identical output on a recorded frame; 0.70 to 0.33 ms in the prologue at 1440p).
- **Depth twins kept** (15/12/2026): a list leaves out the copies between a depth texture and its twins when they already hold the same (about 0.2 to 0.35 ms at 1440p; `LARP_TWIN_KEEP=0` makes every copy).
- **Uploaded copies packed** (15/12/2026): small uploaded title copies are placed in shared zeroed heaps instead of each being committed (about 450 MB less lost to 256 KiB rounding; `LARP_PACK_UPLOADED=0` commits each). The card memory line also reports how full the streamed texture heaps are.
- **Structured exits for the scattering gathers** (15/12/2026): `LARP_STRUCTURED_EXITS` on by default for the five `CS_Gather_Classified` programs (one wave more each; 1.10 to 1.29 times as fast in a replay, same output). About 0.2 ms a frame at 1440p. `0` turns it off.
- **Deferred lighting replaced** (14/12/2026): our own forms of `48e74d16cbfa45e3` (no sun; 100 VGPRs, was 201; about 1.4 ms faster in the prologue at 1440p) and `1cd9bc634417a981` (sun; 100 VGPRs, was 186).
- **Cloth lighting and shadow masks replaced** (15/12/2026): `21e71a8255a23fba`, `78a7a69c077ecfdc` (sheen; about 119 VGPRs, was 235/248) and the shadow masks `5cf00dc39042edaf`, `0a5ecfee6b79e13b` (structured exits; 128 and 119 VGPRs, was 256 and 203). About 1 ms faster in a shop at 1440p.
- **Plain legacy multiplies** (14/12/2026): `LARP_LEGACY_MUL_PLAIN` on by default (`0` keeps the console's
  0 x anything = 0). Mesh records' vertex shader loads only what the pixel program reads
  (`LARP_RECORDS_VS_BY_USE`, on). About 2.7 ms faster on the city cinematic at 1440p.
- **Fewer lane selects in translated programs** (14/12/2026): `LARP_TRIM_GUARDS` and `LARP_SAME_LOADS`,
  both on by default. Shadow masks and tiled lighting about 4.7 ms faster in the prologue at 1440p.
- **Exposure histogram replaced** (14/12/2026): our own form of `fd46520032208bed`, about 0.4 ms faster.
- **Shadow cascades translated, not replaced** (14/12/2026): the hand-ported replacement of
  `CS_ShadowRenderTiledCascades` (`191ecaed66eea3b1`, 165 VGPRs) is taken out; the translator's own
  form (71 VGPRs) runs instead. On an RX 5700 XT the pass goes from about 4.3 to 0.65 ms a frame
  (same save and route), with no visible difference in the sun's shadows.
- **Screen-probe light without ray tracing** (13/12/2026): on cards without ray queries the screen
  probe rays (`ActivateRays` through `RayMiss`, about 5.5 ms a frame on an RX 5700 XT) are left out.
  Our pass writes their filters' outputs instead: it places the extra probes, traces each probe's 64
  directions against the scene depth, takes last frame's lit colour where a ray hits, the sky in
  view where it leaves through an opening, and the probe's own mean of hits inside rooms (bit 3 of
  the scene stencil). The title's gathers, temporal filter and lighting use that light as their
  own. About 0.3 ms a frame; the probe chain goes from about 7.5 to 2.5 ms. The ambient fill no
  longer draws while it runs; its light levels still feed the holds. `LARP_SCREEN_PROBES=title`
  keeps the title's programs, `LARP_SCREEN_PROBES_TRACE=0` gives back the fill.
- **Light holds on cards without ray tracing** (13/12/2026): the particles' light volume is held at
  twice the light around it (it was the blue haze and floating specks in rooms) and missed
  reflections at the light around them (`LARP_HOLD_PARTICLES`, `LARP_HOLD_REFLECTIONS`).
- **Mesh records: corner weights and partial-sum clamps** (13/12/2026): plain records draws whose
  pixel shader reads barycentrics get them from the vertex shader instead of a geometry stage
  (`LARP_RECORDS_CORNER_WEIGHTS`, set by `play-rx5700xt.cmd`), and the clamps add a batch's costs
  in eight partial sums (`LARP_CLAMP_PARTIALS=0` for the old walk). About 1.2 ms a frame less on an
  RX 5700 XT.
- **Mesh batches set less** (13/12/2026): a batch's replay leaves out the root arguments and the
  pipeline the item before set the same (`LARP_MESH_SKIP_BINDS`), and a gathered execution no
  longer sets its pipelines before the replay does (`LARP_MESH_DEFER_PIPELINE`). Less of the
  recording threads' time.
- **Mesh records: less work for what is not drawn** (13/12/2026): the vertex shader drops a culled
  primitive before it reads its values, and the compute pass writes its index list only with
  `LARP_MESH_RECORDS_INDEXED=1`. A primitive's edge flags are left out of its vertex indices
  (`LARP_MESH_EDGE_FLAGS=0` for the old reading). Shaders are translated again once.
- **Mesh records batches** (12/12/2026): records are stored component-major; batched
  `ExecuteIndirect`s no longer set a root argument; viewport, scissor, blend, depth bounds and
  stencil changes no longer end a batch unless the value changes; direct mesh dispatches join the
  batch; the records buffer is split in two halves so only every other batch waits; and a batch's
  clamps run in one dispatch per argument buffer. Each part can be turned off (see
  `docs/environment-variables.md`).
- **Up to 128 mesh executions a batch** (12/12/2026), up from 32. In the city most batches ended
  only because they were full. The largest batch took 62 MB of its 128 MB half. About +1.5 to
  +2.5 fps in the heaviest scenes on an RX 5700 XT.
- **Fog local lights left out on cards without ray tracing** (12/12/2026): the fog's lamp glow
  cost about 4.3 ms a frame. `LARP_FOG_LOCAL_LIGHTS=1` keeps it.
- **Cheaper shader forms on AMD** (12/12/2026): a legacy multiply by a constant is one exact
  multiply-add, constants stay float constants, AMD's own max/min, fract and clamp, a sign test
  on raw offsets, no 2 GB offset clamp, and four-dword buffer loads. Shaders are translated again
  once.
- **Native half math** (12/12/2026): on cards with native 16-bit shader ops the console's
  16-bit float math runs as half math instead of f32 math plus a long rounding sequence. The
  face rig's matrix programs drop from about 30,000-58,000 card instructions to 1,500-2,600.
- **Half conversions by the card** (12/12/2026): a startup check runs the card's f32 to f16
  conversions on the edge cases, and native half math into the subnormal range, and compares
  them with the console's bits; only what matches is used. On AMD the plain round-to-nearest
  conversion rounds toward zero, so rounding to nearest is the card's toward-zero conversion
  rounded by its remainder (about 17 operations instead of 43). The main mesh pixel shader goes
  from 4,316 to 3,060 card instructions, the tree imposters from 4,222 to 3,005. Shaders are
  translated again once.
- `LARP_MESH_STEPS` now names what ended each mesh batch, and `LARP_CARD_TIMES` reports the most
  records-buffer bytes one batch took.

#### From larpcity/larp (picked, 12/12/2026)
- Loader: `monitorx`/`mwaitx` patched in place, `insertq` run natively (#5559, #5616, #4362), and
  the fence spin at `+0x4FB0AD0` waits on its address (#4477, #5602). Frame prep in the city went
  from 5.9 to 2.6 ms.
- GPU: redundant barriers merged, static root SRVs (#5497), allocators kept on their thread
  (#5573), and AMD root signatures (#5401). About +1 fps in heavy scenes. The pipeline cache is
  rebuilt once.
- Shader fixes: #2068, #3641, #2095, #4584, #4916, #5918, #3832, #1837. Every program is
  translated again once.

## [1.0.8-beta.3] - 2026-12-14

- New launcher: LumeGX Vista Community 3.1.0 by dgm21 (https://github.com/dgm21/LumeGX-Vista, GPL-3.0-or-later), with English, Spanish and Brazilian Portuguese, Community, Lab, Tools, backups and recovery. Credits in `apps/larp-launcher/CREDITS.md`.
- The launcher keeps HelixSR's Preset K "Get it" row and updates itself from this repository; launcher and engine releases are kept apart.
- A failed DirectStorage read names its file and calls a file that does not inflate damaged (LumeGX-RDNA1 #14).
- Interior lighting retuned within the daylight profile (local light grid, contact shadows, highlight reflection and glow, adaptive floor).
- Mesh batch replay reorganized (per-thread argument pool, captured compute roots); new experimental switches stay off by default: grouped draws, scalar clamp, texture submit drain, small-cull trial, Anti-Lag 2 alternation, submit gaps and thread CPU timings.
- See [installation and notes](docs/beta-1.0.8.md) in Portuguese and English.

## [1.0.8-beta.2] - 2026-12-13

- Defer pipeline installation for batched mesh records until replay. Add an independent Advanced toggle and invalidate the cached pipeline even when binding fails.
- Retain a pipeline and its root signature under one lock. Keep the existing memory pressure, mirror, ambient lighting and argument reuse fixes.
- Use the 16 GB reference profile on fresh installs. Keep existing settings on upgrade and offer the same profile in Quality. Prefer Balanced for RX 5000 at 1080p with HelixSR.
- See [installation, profile and limitations](docs/beta-1.0.8.md) in Portuguese and English.

## [1.0.8-beta.1] - 2026-12-13

- Reuse bounded per-thread mesh argument storage and skip unchanged bindings within a pass.
- Adapt ambient lighting and exposure in interiors on cards without ray queries.
- Report FPS, draws and frame costs over the entire reporting window.
- Add an optional four-core, 16 GB launcher profile and separate lighting and CPU controls.
- Allow a stable release to replace its corresponding beta without offering older builds.

[Instalação e opções da beta](docs/beta-1.0.8.md)

## [1.0.7] - 2026-12-11

### Added
- **Counts by the title's render phase** (11/12/2026, diagnostics): `LARP_PHASE_COUNTS=1` prints per frame each
  phase's draws, mesh dispatches, indirect executions and dispatches, its recording threads' time and the part
  of it they ran, and per recording thread its time in phases; with `LARP_CARD_TIMES` the card's time by phase.
  On an i3-10105 the eight recording threads ran only 31 to 53% of their time in phases: the processor, not one
  thread, sets the frame. Device-removed reports now carry the addresses a batched mesh records command reads.
- **Four storage workers on processors of 5 to 8 threads, from the LumeGX launcher** (11/12/2026): the
  layer starts one DirectStorage worker per logical processor (8 on an i3-10105). In one run on that PC
  with an RX 5700 XT, 8 workers and 4 taking reads in turn every 10 s (`LARP_DSTORAGE_WORKERS_ALTERNATE`,
  120 windows in the world), 4 served the same bytes (some 268 MB a window) in half the workers' time
  (6.5 to 3.6 s a window), reads waited less for a worker (50 to 36 ms on average) and the slow windows
  were faster (90th percentile 99 to 82 ms). The median frame moved -0.7%, inside the noise. The launcher
  now asks for 4 on a PC with 5 to 8 logical processors (VODKA runs 4 on PCs with 16 GB or less); a
  bigger processor keeps one per thread, as nothing was measured there. `extra` still overrides it.
  `LARP_DSTORAGE_WORKERS_ALTERNATE=<n>` (with `LARP_DSTORAGE_WORKERS_LOW`) is the measuring switch.
- **The mesh records' batch flush asks for a command signature once per run of equal keys** (11/12/2026):
  `flush_mesh` asked `batch_signature` (a mutex and a linear search) for the signature of every item's
  compute and draw ExecuteIndirect, some 7,000 to 8,000 calls a frame in the street, though most items
  have the key (root signature, root parameter, draw or not) of the item before. Each loop now keeps the
  last key and signature for the length of one flush and answers an equal key from it. In two 4-minute
  runs on an RX 5700 XT, with the old and the new path alternating by frame-rate window (windows of
  3,000 draws a frame and more, 13 and 17 adjacent old/new pairs), the step row of `LARP_MESH_STEPS`
  fell in every pair: 4.1 to 5.3 ms a frame with the old path, 0.9 to 1.0 ms with the new (paired
  difference -2.8 ms, sd 1.4, and -4.1 ms, sd 2.4). The frame time is inside the noise (adjacent
  windows differ by 15 to 20 ms, sd), so no gain in frame rate is claimed. `LARP_RECORD_SHORTCUTS=old`
  gives the old path back; `LARP_RECORD_SHORTCUTS_ALTERNATE=<n>` alternates them for measuring.
- **The title's own crash reports in the logs' zip** (10/12/2026): `larp zip-logs` adds the newest
  three `data\<title>\temp\*.crash.log`, which the title's Breakpad writes at each crash (some 2.5 KB:
  the script program running, the mission and its stage, the animated scene, the player's position).
  A crash inside the title's script interpreter (`+0x3de5030`, `+0x3de5cea`, LumeGX-RDNA1 #7, #8)
  names nothing else. The minidump beside them is left out.
- **A "Get it" button for Preset K in the LumeGX launcher** (13/12/2026): the launcher's HelixSR
  install builds the network only, so a PC that got DLSS from the launcher never had `bin\helixsr\k`
  and never saw the DLSS network choice. With HelixSR in place and Preset K not, Tools, Status has a
  row with its own button: it fetches HelixSR's release again and runs its setup with
  `--fg-only --preset-k` (Preset K alone, NVIDIA's DLL fetched, used once and deleted), checks
  `--status` for `k=1`, and puts `k` in place whole or not at all, keeping an earlier `helixsr.ini`.
  The Quality page says where to get it while it is missing.
- **HelixSR's Preset K as the DLSS network in the LumeGX launcher** (10/12/2026): once HelixSR's
  setup has built its optional Preset K (NVIDIA's DLSS 4 transformer network, `--preset-k`) into
  `bin\helixsr\k`, the Quality page shows a DLSS network choice: Model E (HelixSR's DLSS network, the
  default) or Preset K, whose DLL is then NGX's core (`LARP_NGX_CORE`). `launcher.ini` keeps it as
  `dlss_model`. Without the folder nothing changes, and a `k` choice falls back to Model E.
- **The title's `clzero` loops run natively on an Intel host** (10/12/2026): `clzero` is the console
  processor's, and on a host without it every zeroing loop of the title's was one illegal-instruction
  exception done by the vectored handler, with a `VirtualQuery` wherever the thread remembered no
  region. A sampled profile of a street on an i3-10105 had about 2.7% of the process's busy samples in
  that path (221 of 9,442 in `VirtualQuery` alone). Before the title runs, the loops of the form the
  handler knows are now replaced by a call to a stub near the image that zeroes the same lines with
  plain 32-byte stores (`larp_loader::clzero`; 6 of 6 loops in this build); afterwards the profile has
  none of those samples. Other `clzero` sites stay with the handler. `LARP_CLZERO_NATIVE=0` leaves all
  to it. A host with `clzero` (AMD Zen) is not touched.
- **The launcher's recommended settings for cards without mesh shaders** (10/12/2026): with
  HelixSR built, DLSS (at most quality) in place of FSR, as on an RTX card: on the RX 5700 XT DLSS
  quality ran at FSR balanced's frame rate with a cleaner picture (LumeGX-RDNA1 issue 2); without it,
  FSR balanced as before, and the suggestion says where HelixSR is got. A frame-rate cap of 30 in
  place of 40, which these cards did not reach. Streamed textures full on cards of 8 GB (1 level
  down under that), now that the layer takes a level off by itself on a card that stays full (1.0.3;
  taken back, see Fixed).
- **Mesh draw batch in the LumeGX launcher** (10/12/2026): the Advanced page's Draws group picks 32
  (the layer's own), 64 or 128 for `LARP_MESH_RECORDS_BATCH`; `launcher.ini` keeps it as `mesh_batch`,
  and a `LARP_MESH_RECORDS_BATCH` in More variables still wins. For measuring on other processors: on
  an i3-10105 the three gave the same frame rate.
- **A full card says so, and gives up a texture level by itself** (10/12/2026, LumeGX-RDNA1 issue 2):
  with the card's memory more than 128 MB past the system's budget for five seconds in a row (an RX
  5700 XT with FSR Quality at 1080p: 6,996 of 6,803 MB, 4 to 5 frames a second with 150 to 190 ms of
  the card's time a frame, where 20 and 37 MB past ran as under it), the layer takes one level off the
  streamed textures for the run, another 30 seconds later while the card stays full, and says so in
  the log (a warning), under the panel's VRAM row (F9) and in the texture detail's line of the menu.
  With no level left, or on a build where the texture detail does nothing, the warning names what the
  player can lower. `LARP_TEXTURE_AUTO=0` leaves the textures as set and only warns. `settings.ini`
  is not changed. Not run on a card yet: the watch's steps are tested, the thresholds are from that
  one report.
- **F10 settings exported and imported from the new look and the launcher** (09/12/2026): the
  export/import the classic panel had (`settings/share.rs`: F10's options, the menu's and the keys in
  one `.ini`, checked value by value on import) gets its two rows in the new look's Display tab, Menu
  section. `larp.exe settings export --settings <settings.ini> --out <file>` and `settings import
  --settings <settings.ini> --file <file>` do the same with the game not running, and the LumeGX
  launcher's Tools tab calls them from Export... and Import... (Windows' file dialogs), then takes the
  imported values in so PLAY keeps them. The menus' language and the output size are no longer in an
  export (someone else's would land on the player), nor taken from one.
- **DLSS on the RX 5700 XT through HelixSR** (09/12/2026): `LARP_NGX_CORE` names an NGX core to load
  before NVIDIA's, and [HelixSR](https://github.com/lonewolf0622/HelixSR)'s `helixsr.dll` is one (NGX's
  D3D12 exports, DLSS's network run as compute shaders on cards without Tensor Cores). The LumeGX
  launcher finds it in `bin\helixsr\` (the folder HelixSR's setup builds on the PC; not shipped, its
  license and NVIDIA's do not allow it), lists the DLSS modes as "(HelixSR)" and passes the variable.
  On the RX 5700 XT, DLSS Quality (720p to 1080p) at the frame rate FSR Balanced had, and a cleaner
  picture. On a card without NVIDIA's DLSS, the Game tab's status has "DLSS by HelixSR, Get it": after
  a question that says what is fetched from where, NVIDIA's license and the build time, the launcher
  fetches HelixSR 3.4.1's release (SHA-256 pinned), Python, numpy and DXC as HelixSR's setup does (same
  sources and SHA-256, into `%LOCALAPPDATA%\HelixSR`), runs `setup\helixsr_setup.py --no-fg --no-hlx
  --yes` (the network alone; not `helixsr-setup.ps1`, whose game installer would update the games that
  have HelixSR), checks `--status` and puts the built `HelixSR` folder in `bin\helixsr`. The build's
  output stays in `bin\helixsr\setup.log`.
- **Crowd, traffic and draw distance in F10** (09/12/2026, from larpcity a55161f6): a Performance
  tab with live sliders for pedestrian density, vehicle density (the title's density getters'
  results scaled, build 1.0.2.1) and a draw distance scale over the object and grass detail
  distances and the small object cull size (`LARP_CROWD_DENSITY`, `LARP_TRAFFIC_DENSITY`,
  `LARP_DRAW_SCALE`). On the RX 5700 XT the frame grows some 10 ms per thousand draws on the CPU
  and the card alike (play52), so fewer things on screen is the largest lever left.
- **A ceiling for the title's auto exposure** (09/12/2026, RX 5700 XT): rooms in daylight blew out
  white, the exposure opening without the bounce light ray tracing gives them (F10 Exposure -2 put
  them right and darkened the street). `LARP_EXPOSURE_DROP` lowers the upper bound in
  `PS_CalculateExposure`'s constants by some EV, so the title's own shader clamps to it;
  `LARP_EXPOSURE_SWEEP=1` steps 0-5 EV for choosing by eye.
- **LumeGX launcher** (09/12/2026, `apps/larp-launcher`, `crates/larp-net`): Clancy's native
  launcher (ka1qux/clancy-larp v1.6.2, `clancy-launcher` and `clancy-net`) ported: a window for the
  game folder, the options, the downloads (Agility SDK, FSR, DLSS, Intel XeSS frame generation from
  Intel's XeSS SDK v3.0.2 release, checked by SHA-256 and signature) and PLAY. The XeSS picker (2x to
  4x) sets `LARP_XESS_FG` and `LARP_XESS_PATH` (`crates/larp-gpu/src/xefg.rs`, already here). Beside
  `larp.exe` in `target\release` it uses the layer's own folder (`%LOCALAPPDATA%\larp`: settings,
  pipelines and logs kept) and starts the game as `play-rx5700xt.cmd` does (Series S, stream budget
  2500, `LARP_PIPELINE_HOLD=drawn`, two background workers, the replacement shaders, FSR from
  `binsr`). Its defaults are the RX 5700 XT's (FSR balanced, 40 FPS, sharpening 1, key prompts, a
  framed window), and its recommendation keeps a card without mesh shaders (RX 5000, Vega,
  Polaris, GTX) at FSR balanced and 40 FPS at most. Left out: Clancy's intro skip, screen-size,
  HDR and metrics rows (no such switches in this layer); updates are only offered to a packaged
  folder.
- **Upstream's mouse and keyboard controls, as Larp-Fall's `controls.ini` has them** (09/12/2026):
  the built-in mouse and keyboard (`gameinput::mouse`, `vehicle`, `mapmouse`) brought up to
  gamingwithhomie/larp main: Classic PC / Modern PC / Custom profiles (Classic PC the default: the game's
  own scheme, Space jumps, Shift runs, Ctrl crouches), keyboard driving, mouse buttons Mouse1-Mouse5 as keys, several keys per action, horn /
  radio / headlights at the wheel, walk, aim sensitivity, puzzle stick drag, pilot-seat flight keys
  and `flight_mouse`, the mouse on the world map, and F10 -> Controls (keyboard driving, controls
  mode, the classic menu's rebinding and export / import). Darner's mouse and keyboard stays as the
  other mode: while it is on the built-in one takes no window message; the 1:1 camera hook serves
  whichever is on. Left out: upstream's HUD panels, virtual HUD, Alt+Enter display mode, the
  performance preset and the DualSense rows of F10. Larp-Fall's own `controls.ini` (the Modern
  layout) reads as written: its `sprint` presses A, which this title's Default scheme makes jump.
- **A census of the layer's time by pipeline** (09/12/2026, `LARP_CENSUS=1`): the street on the RX 5700 XT
  is bound by the processor, the layer's recording some 180 ms a frame summed over the title's threads,
  dispatches (1,223 a frame) and indirect executions (5,205) the largest parts. Every ten seconds the log
  names the forty heaviest pipelines and splits an indirect execution's time into its steps.
- **No white glare from windows indoors** (09/12/2026, RX 5700 XT): on a host without ray queries
  the title's local fog volumes (`PS_FogVolumeProxy`) are left out. The haze inside houses lit up as
  if no wall held the sun back, and facing a window or a door the sun came through the whole room went
  white; bloom, glare, flares, volumetric light and the diffusion in-scattering were left out in turn
  without effect (play65-play72), the fog volumes alone took it away (play73) and the world's fog
  stays. `LARP_FOG_VOLUMES=1` keeps them.
- **A sweep over the passes that add light to the finished frame** (09/12/2026, test switch
  `LARP_POST_SWEEP=1`): a house in daylight stood under a white veil with streaks of light on the
  RX 5700 XT, with the ambient fill at 0 and with the exposure 5 EV lower alike (play63, play64).
  Every five seconds one group is left out (fog, the diffusion in-scattering, volumetric light,
  the wide bloom, the glare), named in the window's title.
- **The heap pass can look at its slots on several threads** (09/12/2026, `LARP_HEAP_PASS_THREADS`,
  off by default): the once-a-frame pass over the view heap's buffer views (shaders that pick buffers
  by an index) was 17 ms a frame on one of the title's recording threads (play45: some 800 slots at
  11.5 us, 6,000 copies asked at 0.7 us). On four threads the RX 5700 XT's i3 made it slower (play46:
  26 us a slot, the pass 33 ms), so one thread stays the default. `LARP_RECORD_TIMES` sums the pass
  and its parts.
- **Table lists built from the best of the recent ones** (09/12/2026): a root slot keeps the lists
  of its last four fills (`LARP_TABLE_SHELF`), and a new fill's list is built from the one that names
  most of its records, under the same rules as a build from the list of the fill before. Measured
  before it (play43, the street by car at night, 5-7 thousand draws): of the layer's 199 ms a frame
  over all the title's threads, binds were 124 ms, and lists built at a fill's first bind 43 ms (8,900
  a frame, 4.8 us each). `LARP_RECORD_TIMES` now splits the binds into their parts, the tables by
  how each list was had and the root views by kind.
- **Faster mesh records on the RX 5700 XT** (08/12/2026): the barriers between a part's compute pass
  and its draw name their stages (`LARP_MESH_RECORDS_SYNC`; the street from 12.0 to 13.5 fps, a
  draw part 6.0 to 4.1 us, play31), and the records' buffer is 128 MB by default (a quarter of the
  parts were extra parts of large records; the card's time in the street 70 to 59 ms, play32). With
  `lod_scale` 0.5, now held (larpcity #1937), the same spot went from 14.8 to 18-20 fps.
- **Mesh records drawn indexed** (cards without mesh shaders, RX 5700 XT): the compute form of a mesh
  program also writes an index list, and its records are drawn with one indexed draw, so the card
  shades each vertex of a group once instead of three corners of every primitive the program may
  declare (378 vertex shader runs for a group of 64 vertices and 126 primitives, also for groups it
  culled whole). Programs with per-primitive outputs, or whose pixel shader reads the primitive id,
  keep the plain draw. Measured before it (play27, play28): the street's frame stayed at 83 ms with a
  third of the pixels, and the records' draws were 22 ms of the frame against 15 for their compute.
  Off by default (`LARP_MESH_RECORDS_INDEXED=1`): in play29 the street drew slower with it, 27 ms a
  frame of records' draws against 22, its transitions adding to what costs there, some 3,750 parts a
  frame of about 12 us each whatever they draw. `LARP_MESH_INDICES_MB` sizes the list.
- **Mesh records in a ring** (cards without mesh shaders, RX 5700 XT): each part of a mesh dispatch
  writes its records at a place of its own in the records' buffer, so its compute pass no longer
  waits for the draw before it: one GPU drain a mesh dispatch instead of two. Measured before it
  (play24, `LARP_CARD_TIMES`): the card 90% busy, mesh record draws 19 of the 32 ms named a frame.
  `LARP_MESH_RECORDS_RING=0` keeps the old order.
- **The title's graphics heap written straight into card memory** where the host has CPU-visible card
  heaps (Resizable BAR / Smart Access Memory): no copy-queue copies of the heap (some 28 MB in about
  3,600 copies a frame) and no submission waiting on them; fewer long frames. `LARP_FED_MAPPED=0` keeps
  the copies. From ka1qux/clancy-larp 25f21397.
- **Streaming pause loan**: while the title waits on its streaming pause, the lowered pool budget
  (`--stream-budget`) is raised as far as the title's own budget and given back after, so loading a
  save on an 8 GB card no longer ends in the title's deadlock check (`0x80000003` at `+0x2279daa`).
  `LARP_STREAM_LOAN=0` / `LARP_STREAM_LOAN_PAST_ROOM=0`. From ka1qux/clancy-larp 90e0fa9e, cb4f26e5
  (larpcity PR #2203).
- Device-removed data (`LARP_D3D12_DRED`) turns on by itself for one run after a run that ended in a
  host GPU failure, so the next failure names the commands and the faulting address;
  `LARP_D3D12_DRED=0` keeps it off. From ka1qux/clancy-larp 90dc05b4.
- The card's memory in the log of every build, every 10 seconds and when its use first passes the
  budget: the system's count of the card's own memory and of the PC's memory shared with it, the
  layer's account on the card with its five largest pools, and what of the alias pool's earlier
  placements is still alive (`card memory:` lines, `crates/larp-gpu/src/hostmem.rs`).
- **Graphics cards without mesh shaders** (D3D12 mesh shader tier 0: AMD Radeon RX 5000 / RDNA 1 such
  as the RX 5700 XT, NVIDIA before Turing). Every mesh dispatch was dropped there (no host pipeline).
  The game's mesh programs now run as **mesh records**: each is translated a second way, as a compute
  program whose thread groups write what they output (counts, primitives' indices, per-primitive and
  per-vertex values) into a buffer of ours, then a vertex shader of ours draws those records, one
  instance a group, with the game's pixel shader (`larp_shader::emit::mesh_records`,
  `crates/larp-gpu/src/meshrecords.rs`). Indirect mesh dispatches (ExecuteIndirect) go through the
  argument clamp, which writes each record's parts as a dispatch and a draw. On by itself on such a
  card; `LARP_MESH_RECORDS=1` forces it elsewhere (and makes `larp translate` check the corpus that
  way: all 8,765 mesh programs validate and get pipelines on an RX 5700 XT).
  `LARP_MESH_RECORDS_MB` sets the records' buffer (default 64 MB; a dispatch whose records do not fit
  runs in parts). An indirect mesh dispatch runs at most `LARP_MESH_RECORDS_GROUPS` groups a record
  (default 4,096; the game's largest asked a few hundred): every part a record may take is executed,
  so parts for 65,535 groups made frame lists of tens of thousands of commands.
- **Graphics cards without barycentrics** (`D3D12_OPTIONS3.BarycentricsSupported` false: RX 5000 /
  RDNA 1). The pixel programs that read the console's barycentrics or one vertex's value
  (`SV_Barycentrics`, `GetAttributeAtVertex`) were refused by the driver there (`E_INVALIDARG`, 33
  programs in about 320 pipelines in the first minutes), and their draws dropped. They are now
  translated to read inputs of ours, which a geometry stage of ours writes from the vertex stage's
  outputs: the three vertices' weights (1 at the vertex, 0 at the others, interpolated by the
  rasterizer) and attributes' values at vertices 1 and 2 (`larp_shader::emit::barycentrics_gs`).
  `LARP_BARYCENTRICS=0` forces this on a card that has barycentrics.
- **Graphics cards without ray tracing** (`D3D12_OPTIONS5.RaytracingTier` below 1.1: RX 5000 / RDNA 1).
  The programs whose structure walks become host ray queries (`sites`) made pipelines the driver
  refused there (64 compute programs in the world: ray-traced shadows, GI, reflections, collision
  traces), and their passes were dropped, leaving what they write as it was. Their query sites now
  miss on such a card (no query, no structure view): the passes run and find nothing. Replacements
  that trace with ray queries are not used there. `LARP_RAY_QUERIES=0` forces this on a card that
  has ray tracing.
- `play-rx5700xt.cmd`: starts the game with this build on an 8 GB RX 5700 XT (Series S, stream budget
  2500 MB, `LARP_PIPELINE_HOLD=none`). It points `LARP_FSR_PATH` at `target\release\fsr` when AMD's
  `amd_fidelityfx_loader_dx12.dll` is there (larp v1.2.0's release has the three DLLs in
  `Larp\bin\fsr`): FSR 3.1 then answers the Series S's FidelityFX pick.
- `LARP_PIPELINE_HOLD=none`: the game is not held at its menu; every pipeline is made beside the game
  and a draw whose pipeline is not made yet is skipped until it is. On a 4-core i3 with an RX 5700 XT
  `all` held the menu for over 20 minutes on a first start; `none` reached the world in about 6, but
  each one-time pass of the loading screen waits for its own pipeline on the game's thread, and with
  about 80,000 pipelines to make after a translator change a run was still loading (window not
  responding) after 15 minutes. `play-rx5700xt.cmd` uses `drawn` with two background workers (six
  took the four cores the game needs: a light scene ran at 19 frames a second with six and at the
  30 cap with two).
- `LARP_QUAD_VARIANTS=0` (test switch): draws with a quad sample mask are drawn whole, without the
  quad mask variant of their pipeline (whose pixels killed at the start go on as helpers of their
  quad), and no variant is made at the start.
- `LARP_PS_VIEW_CLAMP=0`, `LARP_RECORDS_BARYCENTRICS=0`, `LARP_HEAP_VIEW=0` (test switches for the
  RX 5700 XT's mesh records hang): pixel programs without view-index clamps (part of the shader
  cache key); mesh records drawn with a pixel program that needs our barycentrics stage left out;
  no heap view, tables' constants read through views made at each bind. None of them ended it;
  `docs/rx5700xt-records-hang.md` records the runs.
- `larp translate`: `LARP_TRANSLATE_ONLY=<hash>,...` translates only those containers;
  `LARP_HOST_AMD=1` and `LARP_HOST_VIEW_LIMITS=<heap>,<title>` (999999,606782 as every host's heaps
  are) translate as the runtime does on such a host, with `LARP_HOST_MAX_WAVE`, `LARP_BARYCENTRICS=0`
  and `LARP_RAY_QUERIES=0` for a card without them (RX 5700 XT).
- `LARP_LEAVE_OUT_NAMED=<part>,...` (test switch): pipelines whose mesh program's name holds a part
  are left out, as `LARP_LEAVE_OUT` does by hash (`Skin` names every skinned ped and vehicle).
- `LARP_INDIRECT_CLAMP=1` (test switch): every indirect record is clamped before it runs, not only
  those of mesh programs run as records.

### Fixed
- **Jason's bathroom (and a trailer in the first mission) no longer removes the device on cards without mesh
  shaders** (11/12/2026): entering the bathroom starts the mirror's reflection, whose stencil prepass
  `95a773fcf109943d` (`MS_VS_TransformD_PositionOnly` with `PS_Prepass_StencilCulling`), run as mesh records,
  read at an address no memory holds and the card was lost (four removals on an RX 5700 XT, reproduced from the
  player's save; issue #11 is the same program). It is now left out on such cards from the start
  (`LARP_MIRROR_PREPASS=1` draws it); nothing was seen missing in the mirror. Ruled out by runs: card memory,
  heap slots reused early, textures read as buffers, its root arguments, the card running behind the title.
  The root cause in the shader is still open.
- **A card that stalls near its budget counts as full** (11/12/2026): the automatic texture drop
  (`LARP_TEXTURE_AUTO`) waited for 128 MB past the budget for 5 s; it now also acts after 2 s within 160 MB of
  the budget with the layer waiting 250 ms or more of each second on the card, the sign of the system paging
  the card's memory. `LARP_TEXTURE_AUTO_STALL=0` leaves this out.
- **The alias pool stays in card memory when the card runs full** (11/12/2026, cards of 8 GB): the pool's
  heaps (the title's render targets and depth buffers) are now at `D3D12_RESIDENCY_PRIORITY_HIGH`, as
  LarpCity (#3789, #4650) and VODKA 0.5.3 have them: at the default priority they were the first thing
  Windows moved to PC memory when a new heap needed room, and the card then waited on them every frame.
  In a run on an RX 5700 XT, each setting change that rebuilds the frame put the card over its budget for
  some 15 s at 2.5 fps and the game came back to 12-19 fps, where it used to stay at ~5 fps until a
  restart; a run with the old priority to compare is still to be made. `LARP_RESIDENCY_ALIAS_POOL=0`
  leaves the default.
- **A failed DirectStorage read names its file, and a game file that does not inflate is called
  damaged** (11/12/2026, LumeGX-RDNA1 #14): a player's RX 5700 XT broke at `+0x4da6315` (`0x80000003`)
  47 minutes into a run, 70 ms after the run's only `dstorage: request failed: zlib` (`offset=18222034960`,
  `hr=0x8007000d`). The line said no file (`name=""` is the request's own name, which the title leaves
  empty). The block at that offset of a good `levels.rpf` inflates to exactly the 262,144 bytes asked, so
  the player's copy was damaged there. The title then fixed up the pointers of a resource built from the
  bytes that did not inflate, and its check (`+0x4da6315`: no chunk of the resource holds the pointer)
  broke. The line now has `file=` (the path the title opened, in lower case). When zlib data from a file
  does not inflate, or a file ends before the read, the line also says the file is most likely damaged
  or cut short and to check the game's files. BCPack's own errors say nothing more (they may be the
  decoder's). `docs/troubleshooting-and-crashes.md` has the offset, with a PowerShell check of that block.
- **A GPU crash in a mesh program run as records leaves its pipelines out at the next start**
  (11/12/2026, a player's RX 5700 on LumeGX 1.0.3): entering a trailer in the first mission (the
  pilot's rescue) removed the device three times, each at `95a773fcf109943d`
  (`MS_VS_TransformD_PositionOnly` with `PS_Prepass_StencilCulling`, an interior's stencil prepass) in
  the batch's clamp or compute pass, reading at an address terabytes past any memory. The removal
  learning took the pixel program of the stopped command's note for `no-live-quads-learned.txt`, a
  program the records' compute pass does not run: the next run translated it in the safer form and
  lost the device at the same command. A stop in a pipeline run as records now writes its mesh program
  to `records-leave-out-learned.txt` (in `cache\shaders`), and the next start on a card without mesh
  shaders leaves its pipelines out (`LARP_RECORDS_LEARNED=0` keeps them). With device-removed data on,
  each clamp, compute pass and draw of a batch of mesh records has a note of its own execution's
  pipeline: before, every command of a batch stood under the last gathered execution's note, so a
  batch of several pipelines named the wrong one. Why that prepass reads so far out there is not
  known yet.
- **The launcher suggests streamed textures a level down on cards of 8 GB again** (10/12/2026,
  LumeGX-RDNA1 #6): 1.0.3 suggested full there, leaving the level to the layer's own step
  (`LARP_TEXTURE_AUTO`), which comes only once the card has stayed full. In #6's log an RX 5700 XT at
  full and 1440p stayed over its budget for 40 s through both of the layer's steps (one level, then
  two), and its device was removed 11 s after the second. Under 9 GB the suggestion is 1 level down,
  as before 1.0.3; a launcher folder opened before keeps its choice until the suggestion is asked for.
- **A GPU hang no longer ends the run as "WaterTarget"** (10/12/2026, LumeGX-RDNA1 #4, #5, #6): a
  removed host device refuses every texture made after it, and when the first such texture was one the
  title's CPU reads (the water's targets, at the first cutscene) the run stopped with `copies back: no
  readback buffer ... (WaterTarget): no host copy of the texture`, with no removal reason, no
  device-removed data and no DRED for the next run (#6's log: a 1504x832 texture refused with
  `0x887A0005` at the hang). Before stopping, the copies back now ask whether the device was removed
  and, if so, end as a host GPU failure (`copyback::buffers::before_stopping`); otherwise the crash
  line names the last texture the device refused, its size, format and D3D12 error.
- **A room no longer turns blue and dark when the camera holds no light, on a card without ray tracing**
  (10/12/2026): with no lit surface in view the ambient fill (a share of the light in view) was nothing
  and the title's exposure opened as far as it goes, 6 EV inside the first house, over the haze alone.
  The exposure's upper bound is now held to 3 EV there (`LARP_EXPOSURE_CEILING`), and the fill has a
  floor given as what it shows with the exposure that far open (`LARP_AMBIENT_FLOOR`, 0.1;
  `LARP_AMBIENT_FLOOR_SWEEP=1` to pick one by eye), which fades as the exposure closes. Not yet
  checked in the game.
- **No more white specks on floors indoors** (09/12/2026, RX 5700 XT): on a host without ray tracing
  the screen-space reflections of opaque surfaces are left out (`LARP_SSR=1` keeps them). The
  reflections' filtered colour is cleared there, and their resolve added the raw screen-space hits
  of bright windows on wooden floors and counters. Found by elimination: clearing each of the screen probes' eight images changed nothing (`LARP_RT_PROBE_SWEEP`), leaving the two SSR passes out
  cleaned the floors (play60).
- **Fixes and CPU cuts from larpcity and larp-amd 4.6.1** (09/12/2026, the ones Larp-Fall v3.0.0 lists
  for the RX 5700 XT): enhanced barrier scopes normalized (#2389), sparse unmaps after the copy
  queue's writes (#2378) and the graphics queue behind the copies before tile mappings (issue 698),
  the local placement budget reserved atomically (pull request 727), a reallocated big block's
  entry dropped first (#2537); redundant fixed-function state calls left out (#1557), untouched empty command lists not submitted (#1230, `LARP_OPT_SKIP_UNTOUCHED_LISTS=0` turns it off), small
  GPU-owned host copies placed in shared 16 MB heaps (#1717).
- **Rooms in daylight no longer blow out white** (09/12/2026, RX 5700 XT): the ambient fill that
  stands in for ray-traced bounce light was a constant in the scene's units, and the title's auto
  exposure, which does not measure it, opened over it in rooms a window lights: any fill made them
  white, none left them dark but for the sun's patch (play49). The fill is now a share
  (`LARP_AMBIENT_FILL`, 0.15) of the mean light of the surfaces in view divided by 1 - their mean
  colour (a white bathroom stayed dark where a green kitchen was right at a plain share, play50),
  worked out on the card by a dispatch of ours before it.
- **Keyboard prompts show Darner's keys** (09/12/2026): with mouse and keyboard on, the key caps
  showed the stand-in pad's keys ("press Tab to open the map", where Tab is the weapon wheel and V
  the map in Darner's bindings): the hand-over of the bound keys to the prompts had been lost, and it came before the settings switched mouse and keyboard on. The prompts now ask for the bound keys when
  the icon movie is drawn. The F10 option "Mouse and keyboard (Darner)" has its text in every
  language.
- **Interiors black or washed out on a card without ray tracing** (RX 5700 XT; seen in the prologue's
  interview room). Three causes, one after another:
  - The console's structure walks of the programs not in the site table read title memory where
    nothing builds a structure, and found hits in what lay there (the glasses reflected a beach,
    the bounce light read garbage). On a host without ray queries a node test of title memory now
    answers as a node of an empty structure (`larp_shader` `empty_walks`, `LARP_EMPTY_WALKS`): every
    such walk misses.
  - Four of the local lights' shadow-ray passes (`CS_TraceShadowRays_Full`, `_Half`, `_Quarter`,
    `_Eighth`) did not translate (a structure view picked from the heap by index, read only for its
    address) and were dropped, leaving their shadow mask stale: the room's air and walls took a
    milky veil. With the walks empty that view's address is taken as 0 (an empty structure), and
    the passes run.
  - What remained is the light the title's global illumination bounces into what the sun does not
    reach, which comes from rays alone: everything outside the window's beam was black (a coat rack,
    the clothes on it, frames, a painting: all drawn, the G-buffer has them). A pass of ours behind
    `CS_ApplyCombinedDeferred` adds to each pixel its G-buffer colour times a fill, times the
    title's own screen-space ambient occlusion (its bent cones, made without rays), into the
    shadows only (`crates/larp-gpu/src/ambient.rs`, `LARP_AMBIENT_FILL`, default 0.3 on such a
    card; `LARP_AMBIENT_AO`; `LARP_AMBIENT_FILL_SWEEP=1` steps through fills shown in the window's
    title). Not the console's light: a fill, chosen by eye against the console's picture.
  - Reflections: eyes sparkled and glasses showed a beach, the hit shading of the ray-traced
    reflections (`CS_RaytracingResolve_<material>`) shading the stale hits other scenes left in its
    buffers (no ray hits on such a card). Those passes are left out there (`LARP_RT_RESOLVES=1` keeps
    them), the reflections' colour is cleared behind its filter each frame, and the misses' reflection
    (the sky, for every ray on such a card, which made eyes in a room's shadow shine) is scaled by
    0.25 (`LARP_RT_MISS_SCALE`, `LARP_RT_MISS_SWEEP=1`); the screen-space reflections stay whole.
- **Card memory lost at every change of a setting that rebuilds the frame** (the upscaler, its mode,
  TAA, motion blur, shadow and mirror quality... in the layer's menu, F10). The title then gives its
  alias pool back and makes every target in a new one; the host copies of the earlier pool stayed
  held by view slots the title did not write again (a title slot holds the resource it shows), and
  with them that pool's heap: some 620 MB. On an 8 GB RX 5700 XT that put the card's use 500 MB past
  its budget. Once the title has released every object of an earlier placement, the slots still
  showing its copies are now made null (a shader that reads one reads nothing), and the copies and
  the heap go (`crates/larp-gpu/src/poolheap.rs`, `let_go_stale`; measured: one pool's heap held
  after 11 such changes). `LARP_POOL_LET_GO_STALE=0` keeps them as before. The frame rate still
  falls after the first such change (11 to 5 frames a second in one street on an RX 5700 XT): the
  title runs some 15 passes more from then on (its temporal resolve, clouds, water, weathering,
  final gather); not solved yet.
- **Black world on a Series S run without DLSS or FSR** (`--console series-s`, no NGX and no
  `LARP_FSR_PATH`, or `LARP_UPSCALER=off`). A Series S picks FidelityFX (mode 7), and with nothing on
  the host to answer it the console's own FidelityFX library ran: its FSR 4 passes do not translate
  (`no DXIL part`), so nothing wrote the upscaled picture and only the HUD and film grain showed. The
  title's pick is now detoured to its own upscaler there (mode 6, the one it takes on a Series X;
  0.6667 of the output). The log says `dlss the title's own upscaler where it would take the
  console's FidelityFX`.
- RX 5700 XT (mesh records): `CS_ProjDecalCut` (`3e28ebd6128bd351`) is left out where mesh programs
  run as records: its dispatches read unmapped memory and removed the device 20 s to 10 minutes into
  the world. `LARP_DECAL_CUT=1` keeps it.
- **RX 5700 XT (RDNA 1): the GPU hang in the world** (`DXGI_ERROR_DEVICE_HUNG`, no page fault,
  seconds to minutes in, mostly at draws of mesh records; Windows went down after some of them).
  AMD's compiler makes a waterfall loop of its own for each heap index a pixel program marks
  non-uniform, and on RDNA 1 such loops did not end. Pixel programs now read those indices as one
  value for the wave and drop the mark (`LARP_PS_NONUNIFORM_FIRST_LANE`, on by default on RDNA 1
  by the card's PCI id; part of the shader cache key): a run drew the world, peds and vehicles for
  22 minutes without a hang, against 5 s to 4 minutes in 13 runs before. Skinned mesh programs are
  drawn again by default (`LARP_SKINNED_RECORDS=0` leaves them out). The 18 runs that narrowed it
  down are in `docs/rx5700xt-records-hang.md`.
- RX 5700 XT (mesh records): peds and vehicles hung the GPU (`DXGI_ERROR_DEVICE_HUNG`) in every
  run that drew them, minutes or seconds into the world (the hang above). Narrowed down with
  `LARP_SKINNED_RECORDS` test switches: their compute pass alone, their records drawn with no pixel
  stage and drawn with a pixel program of ours did not hang (`compute`, `nops`, `ps`); with the
  title's pixel programs they did. A lane missing from its wave's `WaveActiveBallot(true)` at the
  entry now takes its own value in a first-lane read, as `IsHelperLane()` lanes already did
  (`emit::lower`, `helper_lane`), for the waterfall loops of pixel programs such as the peds'
  (`3847458f4cebb0ba`, nine nested); about half of the title's pixel programs change by that one
  ballot, taken once at the entry (one at each of the 21 reads of the peds' program made the
  driver take 26 s per pipeline of it, 4 s at the entry). That is not the whole fix: runs with the
  changed pixel programs given as offline translations went 11 to 20 minutes in the world without
  a hang, but four runs of the play build, which translates them itself, lost the device 30 s to
  3.5 minutes in, each at the barrier after an indirect mesh execution of a `TransformSkinD`
  program run as records, with a different pixel program each time. With skinned mesh programs
  left out a vehicle's unskinned records hung too: the hang was in draws of mesh records in general
  (fixed above).
- Device removal learning (`no-live-quads-learned.txt`): a program named by several stopped lists
  is written once, not once per list.
- Device removal report (`LARP_D3D12_DRED=1`): when the GPU stopped at a barrier, the pixel program
  of the draw that barrier waits for is the one learned for `no-live-quads-learned.txt`, not only a
  draw the GPU stopped in; the report lists the commands after that barrier.

### From gamingwithhomie/larp v1.2.0
On top of larp-amd 4.5.1, which has most of v1.2.0's shader batch:
- A descriptor join's skip is taken wave-wide only in a thread group of one console wave, so a group
  barrier in the skipped region cannot deadlock (214411c, review of #1347; 4.5.1 had the first form).
- Permlane, `ds_swizzle`/`ds_bpermute` and scalar bitwise passthroughs, and float sign-bit idioms
  (`v_bfi_b32`, `v_and_or_b32`), are typed right for integer image loads (8f45a5c).
- Faster shader translation, output bit-exact (SteamEngineAmur #1092/#1140: 5ed69ae, 17f7c2f,
  5da0942, 2c7209f, 841b670; ExzoTikStyle: efc9db1, b4c4d59).

## [2026.12.06-amd-4.3-test1] – 2026-12-06 (pre-release)

Test build for AMD Radeon RX 6000 (RDNA 2), on top of 2026.12.05-amd-4.2. Shader recompile: yes.

### Fixed
- RX 6000: the AMD crash fix (`heap_first_lane`) only in pixel shaders; in compute shaders the first
  thread's texture index went to every thread (crashes with damage effects and in cutscenes, #13;
  probably the green water and lights) (5d7f95f).
- RX 6000: compute 3e28ebd6128bd351 (first-cutscene crash) has its heap indices marked non-uniform,
  on by default on RX 6000; `LARP_HEAP_NONUNIFORM` / `heap_nonuniform` to change the list (39da78c).
- A second descriptor heap keeps its table until the GPU has run the list (22dd01b, from
  gamingwithhomie/larp a3eef66).
- Unfilled indirect draw and mesh records run empty; direct mesh dispatches are capped (e670613,
  from gamingwithhomie/larp 037e2b7).
- Boat mission: no hang after the binoculars scene (a128ae1, from gamingwithhomie/larp PR #103).
- Pipeline wait no longer drops one-time colour-table and skin draws (fea84bb, from
  gamingwithhomie/larp c048b3a, #335).
- The device-removed data is logged before a crash stops the game (464871e).

### Added
- First-person view: F7 or the F10 menu (1337ebc, from gamingwithhomie/larp PR #86).
- F10 menu: mouse and keyboard (Darner) on and off (464871e).
- Frame generation without the HUD in the generated frames (d2a20de, from gamingwithhomie/larp
  PR #84); off by default in the package (`fg_hudless`) after a crash report (#56).
- `LARP_DSP_GAIN` and `LARP_DSP_CONVOLVE=0` against crackling sound (e49298a).
- Package: launcher options Pipeline wait, CPU cores, Shader compile threads; `options.ini` keys
  `pipeline_wait`, `cpu_cores`, `compile_threads`, `heap_nonuniform`, `fg_hudless`, `leave_out`.

## [2026.12.05-amd-4.2] – 2026-12-05

Back to the base that worked: **2026.12.05-amd-3 with the RX 6000 fix of test build 3**. amd-4 and
amd-4.1 (upstream v1.1.0 merged) left characters drawn as their hair alone for some players and are
withdrawn; their changes come back one at a time once that is found. Built on gamingwithhomie/larp
v1.0.10.

### Fixed
- **AMD Radeon RX 6000 (RDNA 2) crash** ("device removed", exit -2005270523) a few seconds after
  entering the world: descriptor heap indices are read as one value for the wave before their handle
  is made (`heap_first_lane`, `LARP_HEAP_FIRST_LANE`). On by default on RX 6000 (AMD cards without
  byte offset views); `on` in `options.ini` (or the launcher) also on other AMD cards, which helped an
  RX 9000 that crashed at the gun shop. Found and measured on an RX 6750 XT by a tester.

### Added
- **Launcher** (`launcher.cmd`): a window to pick the console, frame rate, the AMD crash fix, mouse and
  keyboard, shader wave width, FSR frame generation version and GPU crash data, then start the game;
  it can also zip the logs for a bug report. Everything is kept in `options.ini`.
- `logs\system.log` at each start: graphics card and driver, CPU, RAM, Windows (no user names).
- `mesh_counts = exact` (`LARP_MESH_COUNTS`), a test switch ported from Darner; off, it did not fix
  the RX 6000 crash.

## [2026.12.05-amd-3] – 2026-12-05

Same `larp.exe` as 2026.12.05-amd-2; the package changes.

### Added
- **`gpu_debug = on`** in `options.ini` (`LARP_D3D12_DRED=1`): for each list of commands the runtime
  keeps how far the card came and the shader programs it ran, so a crash ("device removed",
  "device hung") names them in `logs\play.log` instead of "no breadcrumbs". Costs some speed;
  turn it on only to send a log of a crash. Off by default.

## [2026.12.05-amd-2] – 2026-12-05

Based on gamingwithhomie/larp up to **v1.0.10**.

### Added
- **Darner mouse and keyboard** as an option (`darner_mouse = on` in `options.ini`, or `LARP_MNK=1`):
  the mouse turns the camera 1:1 instead of emulating the right stick; mouse buttons follow the seat
  (on foot, driving, flying). Click into the window to capture the mouse, **F6** lets it go and takes it
  back, **[** and **]** change the sensitivity. Off by default; when on, the built-in mouse and keyboard
  is not used. Port by IndianStalker of Darner's code (GPL-3.0).
- **`bindings.ini`** beside `series-x.cmd` is read for the Darner keys without a switch
  (`LARP_MNK_BINDINGS` still wins). The package ships one with Darner's defaults.
- **Borderless fullscreen** in the F10 menu (on/off, takes effect at once, `LARP_BORDERLESS`).
  Alt+Enter still switches.
- **FSR frame generation version** can be pinned: `fsr_fg_version = 3.1 | 4.0` in `options.ini`
  (`LARP_FSR_FG_VERSION`). A pin the runtime refuses falls back to its own pick.
- **`LARP_FSR_VERSION=3`** pins the FSR upscaler to 3.1.6 (from gamingwithhomie's `amd-test`).
- `options.ini`: `wave_lanes`, `darner_mouse`, `fsr_fg_version`.
- The pipeline progress panel says that you can continue once the pipelines are compiled.

### Changed
- **English is the default language.** The OS language only when asked for (`LARP_LANGUAGE=auto`);
  any language can still be picked in F10.
- Merged gamingwithhomie/larp v1.0.7 to v1.0.10: water surface mosaic fix, letterbox/pillarbox on
  16:10, 21:9 and 32:9 monitors, faster pipeline prewarm, indexed DirectStorage checks, phone call
  audio, custom resolution fix, 7 UI languages, smoother built-in mouse look, stable shader cache keys
  across line endings.

### Fixed (AMD Radeon)
- **Faces and water:** compute programs that a card with 64-lane waves refused to translate (they were
  dropped, 14 dispatches per frame) are now tried without their early-outs and skips, and, if still
  refused, translated with the forms for 32-lane waves that are tested on NVIDIA. Every program that
  translated before stays as it was.
- Four replacement shaders made for 32-lane waves declare `WaveSize(32)`, so an AMD card runs them as
  NVIDIA does.
- **BVH builder atomic UAV fences** on AMD (`LARP_BVH_FENCES=0|1` overrides; from gamingwithhomie's
  `amd-test`, a port of VIctory-Belobug-AMD / Darner).

### Notes
- Use the **complete ZIP**: `bin\larp.exe` belongs to the `bin\shader-replace` of the same package.
- The first start translates every shader once (20 to 30 minutes).
- Known: with frame generation on as a Series X, the HUD wobbles (it goes through the interpolation);
  as a Series S it does not.
- Tested on an AMD Radeon RX 7800 XT (RDNA 3) with ray tracing on.

## [2026.12.05-amd-fix] – 2026-12-05

Based on gamingwithhomie/larp `1c2a608` with its changes up to `d5656ef3`.

### Fixed (AMD Radeon)
- **Black picture:** the descriptor heap is 1,000,000 views on every card, as on NVIDIA. On AMD it was
  2,097,152, while the replacement shaders have the slots of a 1,000,000-view heap built in (the null
  slots 606,782 and 999,999 and the heap view at 606,783): lighting and ray-traced shadows read other
  views and the picture came out black. `LARP_VIEW_HEAP=uncapped` keeps the larger heap.

### Added
- `LARP_HOST_MAX_WAVE` (32 or 64): the wave width the shader translator assumes; the card's widest by
  default.

### Notes
- The first start translates every shader once.
- Tested on an AMD Radeon RX 7800 XT (RDNA 3) with ray tracing on.
