[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$Build,
    [string]$Cache
)
$ErrorActionPreference='Stop'
$project=(Resolve-Path -LiteralPath "$PSScriptRoot\..\..").Path
$src=Join-Path $project 'target\release'
$dest=Join-Path (Resolve-Path -LiteralPath $Build).Path 'target\release'
if (!(Test-Path "$dest\larp.exe") -or (Test-Path "$dest\launcher.ini") -or
    !(Test-Path "$dest\..\shader-replace\fd46520032208bed.compute.dxil") -or
    (Test-Path "$dest\..\shader-replace\191ecaed66eea3b1.compute.dxil")) {throw 'Expected a fresh, isolated release with the new shaders.'}
foreach ($item in 'larp-launcher.exe','controls.ini','D3D12','fsr','fsr4-rdna1','helixsr','helixsr-fsr','xess') {
    if (Test-Path -LiteralPath "$src\$item") {
        Copy-Item -LiteralPath "$src\$item" -Destination $dest -Recurse
    }
}
$ini=[IO.File]::ReadAllText("$src\launcher.ini")
$extra=';LARP_RECORDS_CORNER_WEIGHTS=1;LARP_FOG_LOCAL_LIGHTS=1;LARP_SCREEN_PROBES=title'
if ($Cache) {
    $absolute=(Resolve-Path -LiteralPath $Cache).Path
    if ($absolute -match '[;\r\n]') {throw 'Invalid cache directory'}
    $extra+=";LARP_CACHE_DIR=$absolute"
}
$ini=$ini -replace '(?m)^mesh_batch = [^\r\n]+','mesh_batch = 128'
$ini=$ini -replace '(?m)^extra = ([^\r\n]*)',('$0'+$extra)
[IO.File]::WriteAllText("$dest\launcher.ini",$ini)
$p=Start-Process -FilePath "$dest\larp-launcher.exe" -WindowStyle Hidden -Wait -PassThru -ArgumentList '--dry-run' -RedirectStandardOutput "$Build\preview.txt" -RedirectStandardError "$Build\preview-errors.txt"
if ($p.ExitCode) {throw 'Launcher preview failed.'}
$preview=[IO.File]::ReadAllText("$Build\preview.txt")
foreach ($flag in 'LARP_MESH_RECORDS_BATCH=128','LARP_RECORDS_CORNER_WEIGHTS=1','LARP_FOG_LOCAL_LIGHTS=1','LARP_SCREEN_PROBES=title',"$dest\larp.exe") {
    if (!$preview.Contains($flag)) {throw "Missing from launcher preview: $flag"}
}
Write-Output "$dest\larp-launcher.exe"
