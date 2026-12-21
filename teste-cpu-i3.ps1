# Run each comparison with the same isolated release. Leave the normal launcher untouched.
[CmdletBinding()]
param(
    [ValidateSet('Base', 'Tabelas', 'Lotes', 'Ambos', 'Agrupar', 'Comparar', 'Reusar', 'CompararCPU', 'CompararEnvio', 'CompararEstado', 'Estado', 'CompararPrioridade', 'CompararAntiLag', 'CompararClamp', 'CompararObjetos', 'CompararPipeline')]
    [string]$Modo = 'Base',
    [ValidateSet('Normal', 'GPU', 'Entrega', 'Filas', 'Tabelas', 'Lotes')]
    [string]$Diagnostico = 'Normal',
    [ValidateSet(2500, 3000)]
    [int]$Streaming = 2500,
    [ValidateSet(0, 1, 4)]
    [int]$Historico = 4,
    [ValidateSet('Original', '0.5', '0.25')]
    [string]$Lod = 'Original',
    [ValidateSet('Original', 'Quality', 'Balanced')]
    [string]$Qualidade = 'Original',
    [ValidateSet('Original', 'Interiores', 'Mapa')]
    [string]$Iluminacao = 'Original',
    [switch]$Verificar
)
$ErrorActionPreference = 'Stop'
$comparar = $Modo -like 'Comparar*'
$estadoFixo = $Modo -in @('Estado', 'CompararPrioridade','CompararAntiLag','CompararClamp','CompararObjetos','CompararPipeline')
if (($comparar -or $Modo -in @('Agrupar','Reusar','Estado')) -and $Diagnostico -eq 'Lotes') {
    throw 'O diagnostico Lotes desativa o agrupamento e o reuso. Use Base com Lotes ou escolha GPU ou Normal.'
}
$original = Join-Path $PSScriptRoot 'target\release'
$bin = Join-Path $PSScriptRoot 'target\cpu-i3\release'
$exe = Join-Path $bin 'larp.exe'
$larp = Join-Path $env:LOCALAPPDATA 'larp'
$title = '7952987A'
$source = Join-Path $larp "data\$title"
$launcher = Join-Path $original 'launcher.ini'
$settings = Join-Path $source 'settings.ini'
$controls = Join-Path $original 'controls.ini'
$helix = Join-Path $original 'helixsr\helixsr.dll'
$shaders = Join-Path $PSScriptRoot 'target\shader-replace'
$ini = @{}
foreach ($line in Get-Content -LiteralPath $launcher -Encoding UTF8) {
    if ($line -match '^\s*(\w+)\s*=\s*(.*?)\s*$') { $ini[$Matches[1]] = $Matches[2] }
}
$game = Join-Path $ini.game_dir 'game_scarlett_master.exe'
foreach ($path in @($exe, $game, $controls, $settings, $helix, $shaders)) {
    if (!(Test-Path -LiteralPath $path)) { throw "Caminho ausente: $path" }
}
if (!$Verificar -and (Get-Process -Name larp -ErrorAction SilentlyContinue)) {
    throw 'Feche o jogo antes de comparar as rodadas.'
}
$d3d = Join-Path $bin 'D3D12'
[void][IO.Directory]::CreateDirectory($d3d)
foreach ($name in @('D3D12Core.dll', 'd3d12SDKLayers.dll')) {
    $dll = Join-Path $original "D3D12\$name"
    $dest = Join-Path $d3d $name
    if (!(Test-Path -LiteralPath $dest)) { Copy-Item -LiteralPath $dll -Destination $dest }
    if ((Get-FileHash -LiteralPath $dll).Hash -ne (Get-FileHash -LiteralPath $dest).Hash) {
        throw "A DLL da pasta de teste difere da original: $dest"
    }
}
$stamp = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
$label = if ($Verificar) { 'check' } else { 'run' }
$dir = Join-Path $larp "cpu-i3\$stamp-$label-$Modo-$Diagnostico"
if ($Lod -ne 'Original') { $dir += "-LOD$Lod" }
if ($Qualidade -ne 'Original') { $dir += "-$Qualidade" }
if ($Iluminacao -ne 'Original') { $dir += "-$Iluminacao" }
$data = Join-Path $dir 'data'
$profileDir = Join-Path $data $title
[void][IO.Directory]::CreateDirectory($profileDir)
Copy-Item -LiteralPath $launcher -Destination $dir
Copy-Item -LiteralPath $controls -Destination $dir
Copy-Item -LiteralPath $settings -Destination (Join-Path $dir 'settings.original.ini')
Copy-Item -LiteralPath $settings -Destination $profileDir
$copiedSettings = Join-Path $profileDir 'settings.ini'
$changes = @{}
if ($Lod -ne 'Original') { $changes['lod_scale'] = $Lod }
if ($Qualidade -ne 'Original') { $changes['upscaler_mode'] = $Qualidade.ToLowerInvariant() }
if ($changes.Count) {
    $text = [IO.File]::ReadAllText($copiedSettings)
    foreach ($name in $changes.Keys) {
        $key = [regex]("(?im)^([ \t]*$name[ \t]*=[ \t]*)[^;\r\n#]*[^ \t\r\n;#]")
        if ($key.Matches($text).Count -ne 1) {
            throw "Esperava uma unica chave $name na copia de settings.ini."
        }
        $text = $key.Replace($text, '${1}' + $changes[$name])
    }
    [IO.File]::WriteAllText($copiedSettings, $text, [Text.UTF8Encoding]::new($false))
}
foreach ($part in @('menu_style.ini', 'saves', 'storage')) {
    $path = Join-Path $source $part
    if (!$Verificar -and (Test-Path -LiteralPath $path)) {
        Copy-Item -LiteralPath $path -Destination $profileDir -Recurse
    }
}

# Override the copied settings only in the child process. Isolate all LARP_* variables.
$start = [Diagnostics.ProcessStartInfo]::new()
$start.UseShellExecute = $false
$start.FileName = $exe
$start.WorkingDirectory = $dir
$start.Arguments = if ($Verificar) { 'config' } else {
    'run "{0}" --execute --console series-s --stream-budget {1}' -f $game, $Streaming
}
$vars = $start.EnvironmentVariables
foreach ($name in @($vars.Keys)) {
    if ($name -like 'LARP_*') { $vars.Remove($name) }
}
foreach ($pair in ($ini.extra -split ';')) {
    if ($pair -match '^\s*(LARP_[a-z0-9_]+)\s*=\s*(.*?)\s*$') {
        $vars[$Matches[1]] = $Matches[2]
    }
}
$vars['LARP_GAME_DIR'] = $ini.game_dir
$vars['LARP_DATA_DIR'] = $data
$vars['LARP_CACHE_DIR'] = Join-Path $larp 'cache'
$vars['LARP_CONTROLS_INI'] = Join-Path $dir 'controls.ini'
$vars['LARP_SHADER_REPLACE'] = $shaders
$vars['LARP_NGX_CORE'] = $helix
$vars['LARP_LOG'] = 'info'
$vars['LARP_DISPLAY_MODE'] = 'borderless'
$vars['LARP_MNK'] = '0'
$vars['LARP_FRAME_GENERATION'] = 'off'
if ($Iluminacao -ne 'Original') {
    $vars['LARP_AMBIENT_DAYLIGHT'] = '1'
}
if ($Qualidade -ne 'Original') { $vars.Remove('LARP_UPSCALER_SCALE') }
$vars.Remove('LARP_XESS_FG')
$vars['LARP_PIPELINE_BACKGROUND_THREADS'] = '2'
$vars['LARP_PIPELINE_HOLD'] = 'all'
$vars['LARP_DSTORAGE_WORKERS'] = '4'
$vars['LARP_SUBRENDER_WORKERS'] = '5'
$vars['LARP_MESH_RECORDS_BATCH'] = '32'
$vars['LARP_TABLE_SHELF'] = [string]$Historico
$vars['LARP_TEXTURE_SUBMIT'] = if ($Modo -eq 'CompararEnvio') { 'alternate' } else { '0' }
$vars['LARP_MESH_SKIP_BINDS'] = if ($Modo -eq 'CompararEstado') { 'alternate' } elseif ($estadoFixo) { '1' } else { '0' }
$vars['LARP_MESH_DEFER_PIPELINE'] = if ($Modo -eq 'CompararPipeline') { 'alternate' } else { '0' }
# Keep scheduling local to the child. Both sides of the experiment use the
# same five recorders, four storage workers, mesh pool and fixed state reuse.
$vars.Remove('LARP_FRAME_THREADS_ALTERNATE')
$vars['LARP_FRAME_THREADS'] = 'off'
$vars.Remove('LARP_ANTILAG2_ALTERNATE')
$vars.Remove('LARP_SMALL_CULL_ALTERNATE')
if ($Modo -eq 'CompararObjetos') {
    $vars.Remove('LARP_DRAW_SCALE')
    $vars['LARP_SMALL_CULL_ALTERNATE'] = '1'
}
if ($Modo -in @('CompararAntiLag', 'CompararClamp', 'CompararObjetos', 'CompararPipeline')) {
    $vars['LARP_ANTILAG2'] = '1'
}
if ($Modo -eq 'CompararAntiLag') {
    $vars['LARP_ANTILAG2_ALTERNATE'] = '1'
}
if ($Modo -eq 'CompararPrioridade') {
    $vars['LARP_FRAME_THREADS'] = 'frame'
    $vars['LARP_FRAME_THREADS_ALTERNATE'] = '15'
}
foreach ($flag in @('DRAW_CALLS', 'MESH_STEPS', 'TABLE_STEPS', 'FRAME_TIMELINE', 'CARD_TIMES', 'ENTRY_STEPS', 'SUBMIT_GAPS', 'THREAD_CPU')) {
    $vars.Remove("LARP_$flag")
}
switch ($Diagnostico) {
    'GPU' { $vars['LARP_CARD_TIMES'] = '1' }
    'Entrega' {
        $vars['LARP_CARD_TIMES'] = '1'
        $vars['LARP_SUBMIT_GAPS'] = '1'
        $vars['LARP_THREAD_CPU'] = '1'
    }
    'Filas' {
        $vars['LARP_FRAME_TIMELINE'] = '1'
        $vars['LARP_FRAME_TIMELINE_FILE'] = Join-Path $dir 'frame-timeline.csv'
        $vars['LARP_CARD_TIMES'] = '1'
    }
    'Tabelas' {
        $vars['LARP_DRAW_CALLS'] = '1'
        $vars['LARP_TABLE_STEPS'] = '1'
    }
    'Lotes' { $vars['LARP_MESH_STEPS'] = '1' }
}
$manifest = @(
    "Modo=$Modo Diagnostico=$Diagnostico Streaming=$Streaming Historico=$Historico LOD=$Lod Qualidade=$Qualidade Iluminacao=$Iluminacao"
    $start.Arguments
    if ((Test-Path -LiteralPath (Join-Path $PSScriptRoot '.git')) -and (Get-Command git -ErrorAction SilentlyContinue)) {
        "Checkout=$(git -C $PSScriptRoot rev-parse --short HEAD)"
        git -C $PSScriptRoot status --short --untracked-files=normal -- apps crates
    }
    foreach ($path in @($exe, $launcher, $settings, $copiedSettings, $controls, (Join-Path $original 'larp-launcher.exe'))) {
        if (Test-Path -LiteralPath $path) { "$((Get-FileHash -LiteralPath $path).Hash) $path" }
    }
    foreach ($key in ($vars.Keys | Sort-Object)) {
        if ($key -like 'LARP_*') { "$key=$($vars[$key])" }
    }
)
$manifest | Set-Content -LiteralPath (Join-Path $dir 'perfil.txt') -Encoding UTF8
Write-Host $manifest[0]
Write-Host "Pasta da rodada: $dir"
$start.RedirectStandardOutput = $true
$start.RedirectStandardError = $true
$stdout = [IO.File]::Create((Join-Path $dir 'play-out.log'))
$stderr = [IO.File]::Create((Join-Path $dir 'play.log'))
try {
    $process = [Diagnostics.Process]::Start($start)
    $outTask = $process.StandardOutput.BaseStream.CopyToAsync($stdout)
    $errTask = $process.StandardError.BaseStream.CopyToAsync($stderr)
    $process.WaitForExit()
    [Threading.Tasks.Task]::WaitAll([Threading.Tasks.Task[]]@($outTask, $errTask))
    if ($process.ExitCode -ne 0) { throw "larp saiu com codigo $($process.ExitCode). Consulte os logs da rodada." }
} finally {
    $stdout.Dispose()
    $stderr.Dispose()
    if ($process) { $process.Dispose() }
}
if ($Verificar) {
    Get-Content -LiteralPath (Join-Path $dir 'play-out.log')
} else {
    Write-Host "Rodada salva em $dir"
    $filters = switch ($Diagnostico) {
        { $_ -in @('GPU', 'Entrega') } { ' --marcas-completas --min-desenhos 1500' }
        'Lotes' { ' --min-desenhos 3500' }
        default { if ($comparar -or $Modo -in @('Agrupar', 'Reusar', 'Estado')) { ' --min-desenhos 1500' } else { '' } }
    }
    if ($Modo -in @('CompararAntiLag', 'CompararClamp', 'CompararPipeline')) {
        $filters = $filters.Replace('--min-desenhos 1500', '--min-desenhos 3500')
    }
    if ($Modo -eq 'CompararObjetos') { $filters += ' --objetos' }
    Write-Host ('python tools\comparar_fps.py "{0}"{1}' -f $dir, $filters)
    if (($comparar -or $Diagnostico -eq 'Entrega') -and (Get-Command python -CommandType Application -ErrorAction SilentlyContinue)) {
        $compare = Join-Path $PSScriptRoot 'tools\comparar_fps.py'
        $options = $filters.Trim().Split(' ')
        & python -B $compare $dir @options
        if ($LASTEXITCODE -ne 0) { Write-Warning 'Analise incompleta. Os logs da rodada continuam salvos.' }
    }
    if ($Diagnostico -eq 'Filas') { Write-Host ('python tools\analisar_filas.py "{0}"' -f $dir) }
}
