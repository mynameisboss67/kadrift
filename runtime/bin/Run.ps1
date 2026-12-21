#requires -Version 5.1
param(
    [ValidateSet('Play','Diagnostics','Prepare')][string]$Mode = 'Play',
    [string]$StateDirectory,
    [string]$GameDirectory,
    [string]$CacheDirectory,
    [switch]$DryRun,
    [switch]$VerifyXeSS,
    [switch]$EarlyInput
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'Config.ps1')
. (Join-Path $PSScriptRoot 'Cache.ps1')

$state = Get-KtoStatePath $StateDirectory
if (!$DryRun) {
    $missing = @(Get-KtoMissingRuntime)
    if ($missing.Count) { throw "Missing in bin: $($missing -join ', '). Re-extract the full runtime." }
    if (Test-KtoRunnerActive) { throw 'Close the running Kadrift instance first.' }
}
if (!$GameDirectory) { $GameDirectory = Read-KtoGameDirectory $state }
if (!$GameDirectory -and !$DryRun) {
    $GameDirectory = Read-Host 'Folder containing game_scarlett_master.exe'
}
if (!$GameDirectory) { throw 'Run Kadrift.cmd and enter the folder containing game_scarlett_master.exe.' }
$title = Resolve-KtoTitle ($GameDirectory.Trim().Trim('"'))
$game = [IO.Path]::GetDirectoryName($title)
$menuSettings = Get-KtoMenuPath $state
$experimentalFoliage = (Read-KtoIniValue $menuSettings 'experimental_foliage') -eq '1'
$dedicated = Get-KtoDedicatedMemory
$autoConsole = Resolve-KtoConsole auto $dedicated
$console = Read-KtoIniValue $menuSettings 'console'
if ($console -notin 'series-s','series-x','ps5-pro') { $console = $autoConsole }
$settingsPath = Get-KtoSettingsPath $state
$proSettingsPath = Join-Path (Split-Path -Parent $settingsPath) 'settings-ps5-pro.ini'
if ($console -eq 'ps5-pro' -and [IO.File]::Exists($proSettingsPath)) { $settingsPath = $proSettingsPath }
$language = Read-KtoIniValue $settingsPath 'language'
if (!$language) { $language = Read-KtoIniValue (Join-Path $PSScriptRoot 'recommended.ini') 'language' }
if ($language -notmatch '^[a-zA-Z]{2,3}(-[a-zA-Z]{2,4})?$') { $language = 'en' }
$writeLogs = $Mode -ne 'Play' -or $VerifyXeSS
$logLevel = if ($Mode -ne 'Play') { 'info' } elseif ($VerifyXeSS) {
    'error,larp_gpu::xefg=info,larp_gpu::xepacing=info'
} else { 'off' }

if ($Mode -eq 'Prepare') {
    $arguments = @('prepare-shaders', $game, '--pipelines', '--lang', $language)
} else {
    $arguments = @('run', $title, '--execute', '--lang', $language, '--', '-skipToIIS')
}

$logDir = $logBase = $null
if ($writeLogs) {
    $logDir = Join-Path $state 'logs'
    $stamp = (Get-Date -Format 'yyyyMMdd-HHmmss') + '-' + [guid]::NewGuid().ToString('N').Substring(0,8)
    $logBase = Join-Path $logDir ($Mode.ToLowerInvariant() + '-' + $stamp)
}

$start = [Diagnostics.ProcessStartInfo]::new()
$start.FileName = Join-Path $PSScriptRoot 'larp.exe'
$start.WorkingDirectory = $state
$start.UseShellExecute = $false
$start.CreateNoWindow = $true
$start.RedirectStandardOutput = $writeLogs
$start.RedirectStandardError = $writeLogs
# Only the path may contain spaces. Double the trailing slash of a drive root before the quote.
$arguments[1] = '"' + ($arguments[1] -replace '(\\+)$', '$1$1') + '"'
$start.Arguments = $arguments -join ' '

# Use a private environment block even when invoked in an existing PowerShell session.
$vars = $start.EnvironmentVariables
$vars['LARP_DATA_DIR'] = Join-Path $state 'data'
$vars['LARP_CACHE_DIR'] = if ($CacheDirectory) {
    $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($CacheDirectory)
} else { Join-Path $state 'cache' }
$vars['KADRIFT_UI_THEME'] = 'standard'
# The normal run reads the F10 selection itself, including on an in-game restart.
$vars.Remove('LARP_KILLS_GO_ON')
if ($Mode -eq 'Prepare' -and $experimentalFoliage) { $vars['LARP_KILLS_GO_ON'] = '1' }
if ($EarlyInput) { $vars['KADRIFT_XELL_EARLY'] = '1' }
if (!$vars.ContainsKey('LARP_DSTORAGE_CACHE_GB')) { $vars['LARP_DSTORAGE_CACHE_GB'] = '4' }
$vars['LARP_GAME_DIR'] = $game
$vars['LARP_KADRIFT_CONSOLE'] = $autoConsole
$vars['KADRIFT_DEDICATED_VRAM_BYTES'] = $dedicated.ToString([Globalization.CultureInfo]::InvariantCulture)
$vars['LARP_RT'] = 'hardware'
$vars['LARP_LOG'] = $logLevel
$vars['LARP_NO_TEARING'] = '1'
$vars['LARP_MVFG_SHORT_TAIL'] = '1'
$vars['LARP_R3_RAM_RESERVE'] = '1'
$vars['LARP_UPLOAD_IDLE_PRESSURE'] = '1'
if (!$vars.ContainsKey('LARP_XESS_NATIVE_OUTPUT')) { $vars['LARP_XESS_NATIVE_OUTPUT'] = '1' }
# Use the tested provider when the driver and SDK offer it.
if (!$vars.ContainsKey('LARP_FSR_VERSION')) { $vars['LARP_FSR_VERSION'] = '4.1.2' }
$vars['LARP_CONTROLS_INI'] = Join-Path $state 'controls.ini'
foreach ($key in 'LARP_ROOT_CONSTANT_RUNS','LARP_INDIRECT_SINGLE','LARP_TARGET_VIEW_HINTS',
    'LARP_MIPS_COVER_FAST','LARP_KEPT_REUSE','LARP_R38_STREAM_PRESSURE','LARP_R35_STABLE_MIPS',
    'LARP_R37_FINE_MIPS','LARP_MIPS_REBOUND') {
    $vars[$key] = '1'
}
$vars['LARP_SEND_AS_PREPARED_IDLE_WEIGHT'] = '128'
if ($dedicated -gt 0 -and $dedicated -le 8GB) {
    $vars['LARP_ARENA_KEEP'] = '160'
    $vars['LARP_TEX_BLOCK_MB'] = '64'
}

foreach ($key in 'LARP_R38_RT_MISS','LARP_ROUND3_FIELD','LARP_R34_PASS_TIMES','LARP_R37_PASS_TIMES','LARP_KEPT_PROFILE') {
    $vars[$key] = '0'
}
foreach ($key in 'RUST_FRAME_TIMES','LARP_CAPTURE','LARP_R36_VISUAL','LARP_R36_STREAM_CSV',
    'LARP_R36_FSR_TRACE','LARP_R36_INDIRECT','LARP_CARD_TIMES','LARP_GPU_TIMING','LARP_VRAM_TRACE',
    'LARP_FRAMESET_CPU_TIMES','LARP_SHADER_PROFILE','LARP_INFLATE_STATS','LARP_R310_PHASE_CPU',
    'LARP_KTO310_PHASE_CPU','LARP_KTO312_THREAD_MAP','LARP_KTO39_SMALL_TRACE','LARP_R2_PSO_TRACE','LARP_KTO39_FACADE_DIR','LARP_INPUT_SCRIPT',
    'LARP_BENCH_ID','LARP_BENCH_RUNS','LARP_KTO312_TITLE_GROUP','LARP_LANGUAGE',
    'LARP_FRAME_GENERATOR','LARP_FRAME_GENERATION','LARP_UPSCALER','LARP_UPSCALER_SCALE','LARP_SHARPENING',
    'LARP_XESS_FG','LARP_FG_TRACE','LARP_R2_MEMORY_TRACE') {
    $vars.Remove($key)
}
if (!$writeLogs) {
    foreach ($key in 'LARP_D3D12_DEBUG','LARP_STACKS','LARP_STACKS_AT_KILL','LARP_R39_PSO_TRACE',
        'LARP_R3_CPU_TRACE','LARP_ROUND2_GPU_TRACE','LARP_DRAW_SPARES_PROFILE','LARP_FRAME_WARP_TRACE',
        'LARP_CLZERO_STATS','LARP_KTO39_HLE_IO_TRACE','LARP_STALE_TRACE','LARP_DUMP_TARGETS',
        'LARP_DUMP_DRAW_BYTES','LARP_DUMP_PIPELINES','LARP_DUMP_PROGRAMS','LARP_ALIAS_POOL_DUMP','LARP_XMA_DUMP') {
        $vars.Remove($key)
    }
}
if ($Mode -eq 'Diagnostics') {
    $vars['RUST_FRAME_TIMES'] = $logBase + '-frames.csv'
    $vars['LARP_R2_MEMORY_TRACE'] = '1'
}
foreach ($folder in 'fsr','dlss','xess','shader-replace') {
    $location = Join-Path $PSScriptRoot $folder
    if ([IO.Directory]::Exists($location)) {
        $key = if ($folder -eq 'shader-replace') { 'LARP_SHADER_REPLACE' } else { 'LARP_' + $folder.ToUpperInvariant() + '_PATH' }
        $vars[$key] = $location
    }
}

if ($DryRun) {
    # Report the actual switches without printing the user's directory.
    $arguments[1] = if ($Mode -eq 'Prepare') { '<folder>' } else { 'game_scarlett_master.exe' }
    [pscustomobject]@{
        mode = $Mode
        language = $language
        console = $console
        physicalDedicatedBytes = $dedicated
        menuStreamBudgetMiB = Read-KtoIniValue $menuSettings 'stream_budget'
        menuCardBudgetMiB = Read-KtoIniValue $menuSettings 'card_budget'
        logLevel = $vars['LARP_LOG']
        writesLogs = $writeLogs
        frameCapture = $vars.ContainsKey('RUST_FRAME_TIMES')
        memoryTrace = $vars.ContainsKey('LARP_R2_MEMORY_TRACE')
        fsrVersion = $vars['LARP_FSR_VERSION']
        experimentalFoliage = $experimentalFoliage
        overlayTheme = $vars['KADRIFT_UI_THEME']
        earlyInput = if ($vars.ContainsKey('KADRIFT_XELL_EARLY')) { $vars['KADRIFT_XELL_EARLY'] -eq '1' }
            else { (Read-KtoIniValue $menuSettings 'xell_early') -ne '0' }
        pipelinePriority = $Mode -ne 'Prepare' -and (Read-KtoIniValue $menuSettings 'pipeline_priority') -eq '1'
        storageCacheGiB = $vars['LARP_DSTORAGE_CACHE_GB']
        idleRamTrim = $vars['LARP_R3_RAM_RESERVE'] -eq '1' -and $vars['LARP_UPLOAD_IDLE_PRESSURE'] -eq '1'
        nativeXeSSOutput = $vars['LARP_XESS_NATIVE_OUTPUT'] -eq '1'
        liveFrameMultiplier = !$vars.ContainsKey('LARP_FRAME_GENERATION')
        tearing = $vars['LARP_NO_TEARING'] -ne '1'
        arguments = $arguments
    } | ConvertTo-Json
    return
}

try { Update-KadriftCache $vars['LARP_CACHE_DIR'] }
catch { Write-Warning "Cache maintenance skipped: $($_.Exception.Message)" }

$gameLocationFile = Join-Path $state 'game-dir.txt'
if (![IO.File]::Exists($gameLocationFile) -or [IO.File]::ReadAllText($gameLocationFile).Trim() -cne $game) {
    Write-KtoText $gameLocationFile ($game + [Environment]::NewLine)
}
Initialize-KtoSettings $state
if (!(Read-KtoIniValue $menuSettings 'style')) {
    Write-KtoIniValues $menuSettings '' ([ordered]@{ style = 'new' })
}
$controls = $vars['LARP_CONTROLS_INI']
if (![IO.File]::Exists($controls)) {
    try { [IO.File]::Open($controls, 'CreateNew', 'Write').Dispose() }
    catch [IO.IOException] { if (![IO.File]::Exists($controls)) { throw } }
}
$settings = Get-KtoSettingsPath $state
$initial = Join-Path (Split-Path -Parent $settings) 'kto-owner.ini'
if ($Mode -ne 'Prepare' -and ![IO.File]::Exists($initial)) {
    [IO.File]::Copy($settings,$initial,$false)
}
$stdout = $stderr = $process = $null
try {
    if ($writeLogs) {
        [void][IO.Directory]::CreateDirectory($logDir)
        $stdout = [IO.File]::Open($logBase + '.log', 'CreateNew', 'Write', 'Read')
        $stderr = [IO.File]::Open($logBase + '.err.log', 'CreateNew', 'Write', 'Read')
    }
    $process = [Diagnostics.Process]::Start($start)
    if ($writeLogs) {
        # Drain both pipes concurrently and preserve UTF-8 output on PowerShell 5.1.
        $outTask = $process.StandardOutput.BaseStream.CopyToAsync($stdout)
        $errTask = $process.StandardError.BaseStream.CopyToAsync($stderr)
    }
    $process.WaitForExit()
    if ($writeLogs) {
        [Threading.Tasks.Task]::WaitAll([Threading.Tasks.Task[]]@($outTask, $errTask))
    }
    $code = $process.ExitCode
} finally {
    if ($process) { $process.Dispose() }
    if ($stdout) { $stdout.Dispose() }
    if ($stderr) { $stderr.Dispose() }
}
if ($code -ne 0) {
    $message = "Runner exited with code $code."
    if ($writeLogs) { $message += " See $logBase.err.log" }
    [Console]::Error.WriteLine($message)
}
exit $code
