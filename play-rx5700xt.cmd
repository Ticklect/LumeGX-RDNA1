@echo off
setlocal EnableExtensions
rem Runs the game on an AMD Radeon RX 5700 XT (RDNA 1, 8 GB): this build's larp.exe, the
rem Series S console (as the README advises for 8-12 GB cards) and a lower streaming budget.
rem The RX 5700 XT has no mesh shaders (D3D12 mesh shader tier 0): larp runs the game's mesh
rem programs as compute passes that write records, drawn by a vertex shader of ours
rem (CHANGELOG, "mesh records"); the log says "mesh programs: run as compute programs".
rem It has no barycentrics either: the pixel programs that read them get a geometry stage of
rem ours (CHANGELOG, "barycentrics"); the log says "host device: pixel programs that read
rem barycentrics ... get a geometry stage". Nor ray tracing: its rays miss.
rem
rem Upscaler: a Series S picks FidelityFX, which FSR 3.1 answers on this card (the log says "dlss
rem FSR: FidelityFX loader ..."). Put AMD's three amd_fidelityfx_*_dx12.dll in target\release\fsr
rem (larp's release has them in Larp\bin\fsr); this script points LARP_FSR_PATH there. Without
rem FSR the game's own upscaler is taken instead, but in three test runs its loading screen never
rem ended that way; the console's FSR 4 does not run here (the world is black).
rem
rem Peds and vehicles are drawn. Until 2026-12-07 this card lost the device (DEVICE_HUNG) seconds
rem to minutes into the world, at draws of mesh records: AMD's own waterfall loops for pixel
rem programs' non-uniform view indices. RDNA 1 cards now read those as one value for the wave
rem (LARP_PS_NONUNIFORM_FIRST_LANE, on by default here); docs\rx5700xt-records-hang.md.
rem LARP_SKINNED_RECORDS=0 leaves peds and vehicles out (no bodies) if a hang comes back.
rem
rem The first start of a new build compiles the game's pipelines (some 60,000 at the title,
rem then about 23,000 on the first loading screen; on a 4-core CPU that takes a long while).
rem With LARP_PIPELINE_HOLD=drawn (the default here) the title waits at its menu, with the
rem count shown at the top, for the pipelines earlier runs drew and dispatched, and at a first start for those players needed; then
rem workers make the rest beside the game. They are kept on disk. With none the title does not
rem wait at the menu, but each of the loading screen's one-time passes waits for its own
rem pipeline, made on the game's thread: the window says it is not responding, and on an
rem i3-10105 a run was still on the loading screen after 15 minutes.
rem
rem Usage: play-rx5700xt.cmd [path\to\game_scarlett_master.exe]
rem   LARP_STREAM_BUDGET  streamed memory budget in MB, or auto (default auto: 3000 on a card of
rem                       8 GB, more on larger ones, 2000 on 6 GB, 1500 below; 2500 or 2000 if VRAM runs out)
rem   LARP_MESH_RECORDS_MB  the mesh records buffer in MB (default 128)
rem   LARP_FSR_PATH       folder of amd_fidelityfx_loader_dx12.dll (default target\release\fsr)
rem   LARP_PIPELINE_HOLD  drawn (default here: the menu waits for the pipelines drawn before),
rem                       none (no wait at the menu; a slow loading screen, see above), all (the
rem                       menu waits for every pipeline: over 20 minutes on a first start with a
rem                       4-core CPU)
rem   LARP_PIPELINE_BACKGROUND_THREADS  workers that make the rest beside the game (default 2:
rem                       the queue runs all session, and more workers take the 4 cores the
rem                       game itself needs)
rem   LARP_DSTORAGE_WORKERS  storage workers that read and inflate (default here 4, the layer's
rem                       is one per logical processor: run ds1 of 2026-12-11 served the same MB
rem                       with 4 in half the workers' time, shorter waits and fewer slow frames)

set "HERE=%~dp0"
set "LARP=%HERE%target\release\larp.exe"
if not exist "%LARP%" (
  echo Build larp first: cargo build --release -p larp 1>&2
  exit /b 2
)
if not exist "%HERE%target\release\D3D12\D3D12Core.dll" (
  echo The Agility SDK is missing: put D3D12Core.dll and d3d12SDKLayers.dll ^(1.620^) in 1>&2
  echo "%HERE%target\release\D3D12\" 1>&2
  exit /b 2
)

set "EXE=%~1"
if not defined EXE set "EXE=%HERE%..\GTA6.Xbox.v1.0.2.1\game_scarlett_master.exe"
if not exist "%EXE%" (
  echo Game not found: "%EXE%" 1>&2
  echo Pass the path to game_scarlett_master.exe. 1>&2
  exit /b 2
)

if not defined LARP_STREAM_BUDGET set "LARP_STREAM_BUDGET=auto"
if not defined LARP_PIPELINE_HOLD set "LARP_PIPELINE_HOLD=drawn"
if not defined LARP_PIPELINE_BACKGROUND_THREADS set "LARP_PIPELINE_BACKGROUND_THREADS=2"
if not defined LARP_DSTORAGE_WORKERS set "LARP_DSTORAGE_WORKERS=4"
rem Records drawn plain whose pixel program reads barycentrics take the corner weights from the
rem vertex shader, with no geometry stage (about 0.7 ms less mesh drawing). 0 turns it off.
if not defined LARP_RECORDS_CORNER_WEIGHTS set "LARP_RECORDS_CORNER_WEIGHTS=1"
if not defined LARP_FSR_PATH if exist "%HERE%target\release\fsr\amd_fidelityfx_loader_dx12.dll" set "LARP_FSR_PATH=%HERE%target\release\fsr"
if not defined LARP_FSR_PATH (
  echo No FSR: put amd_fidelityfx_loader_dx12.dll and the other amd_fidelityfx_*_dx12.dll in 1>&2
  echo "%HERE%target\release\fsr\" ^(larp's release has them in Larp\bin\fsr^). 1>&2
)
rem The compiled replacement shaders (apps\larp\build.rs puts them there).
if not defined LARP_SHADER_REPLACE set "LARP_SHADER_REPLACE=%HERE%target\shader-replace"

"%LARP%" run "%EXE%" --console series-s --stream-budget %LARP_STREAM_BUDGET% --execute
exit /b %errorlevel%
