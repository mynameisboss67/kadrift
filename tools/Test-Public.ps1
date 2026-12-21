#requires -Version 5.1
[CmdletBinding()]
param([switch]$Staged)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Assert-KtoTest([bool]$Condition, [string]$Message) {
    if (!$Condition) { throw "FAILED: $Message" }
}

$root = Split-Path -Parent $PSScriptRoot
$runtime = if ($Staged) { Join-Path $root 'dist\Release' } else { Join-Path $root 'runtime' }
. (Join-Path $runtime 'bin\Config.ps1')
$tempRoot = [IO.Path]::GetFullPath([IO.Path]::GetTempPath()).TrimEnd('\')
$test = Join-Path $tempRoot ('kadrift-test-' + [guid]::NewGuid().ToString('N'))
$game = Join-Path $test ('Title [1] & ' + [char]0x0418 + [char]0x0433 + [char]0x0440 + [char]0x0430)
$state = Join-Path $test 'state folder'
try {
    [void][IO.Directory]::CreateDirectory($game)
    [IO.File]::WriteAllBytes((Join-Path $game 'game_scarlett_master.exe'), [byte[]]@())
    $start = Join-Path $runtime 'Kadrift.cmd'
    $play = & $start -StateDirectory $state -GameDirectory $game -DryRun | ConvertFrom-Json
    Assert-KtoTest ($LASTEXITCODE -eq 0 -and $play.mode -eq 'Play' -and !$play.frameCapture -and
        $play.logLevel -eq 'off' -and !$play.writesLogs -and !$play.pipelinePriority -and $play.nativeXeSSOutput -and !$play.memoryTrace -and $play.language -eq 'ru' -and !$play.experimentalFoliage -and !$play.tearing -and
        $play.liveFrameMultiplier -and $play.earlyInput -and ($play.arguments -join ' ') -eq
        'run game_scarlett_master.exe --execute --lang ru -- -skipToIIS') 'Direct CMD with spaced Unicode folder'
    Assert-KtoTest (![IO.Directory]::Exists($state)) 'Dry run must not write state'
    Assert-KtoTest ((Resolve-KtoConsole auto 8GB) -eq 'series-s' -and
        (Resolve-KtoConsole auto 12GB) -eq 'series-x' -and (Resolve-KtoConsole auto 16GB) -eq 'series-x') 'Adaptive console defaults'
    Write-Host 'PASS  Direct CMD, Unicode directory, automatic console, quiet play, dry-run isolation'

    Write-KtoText (Join-Path $state 'game-dir.txt') ($game + "`r`n")
    Initialize-KtoSettings $state
    $settings = Get-KtoSettingsPath $state
    $menu = Get-KtoMenuPath $state
    Assert-KtoTest ((Read-KtoIniValue $settings 'frame_generator') -eq 'xess' -and
        (Read-KtoIniValue $settings 'frame_generation') -eq '5x' -and
        (Read-KtoIniValue $settings 'resolution') -eq '1920x1080' -and
        (Read-KtoIniValue $settings 'upscaler_mode') -eq 'quality 62.5%' -and
        (Read-KtoIniValue $settings 'shadow_soft_shadows') -eq 'low' -and
        (Read-KtoIniValue $settings 'tree_quality') -eq 'default' -and
        (Read-KtoIniValue $settings 'language') -eq 'ru' -and
        (Read-KtoIniValue $menu 'xell_early') -eq '1' -and
        (Read-KtoIniValue $menu 'style') -eq 'new' -and (Read-KtoIniValue $menu 'perf_overlay') -eq '1') 'Fresh XeSS preset and Kadrift settings'
    Write-KtoIniValues $settings 'picture' ([ordered]@{language='en'; frame_generation='5x'})
    Write-KtoIniValues $menu '' ([ordered]@{console='series-x'; stream_budget='4000'; card_budget='12288'; perf_overlay='1'; xell_early='0'; experimental_foliage='1'; pipeline_priority='1'})
    $savedPicture = [IO.File]::ReadAllText($settings)
    Initialize-KtoSettings $state
    Assert-KtoTest ([IO.File]::ReadAllText($settings) -ceq $savedPicture) 'Saved F10 settings'
    $play = & $start -StateDirectory $state -DryRun | ConvertFrom-Json
    Assert-KtoTest ($LASTEXITCODE -eq 0 -and $play.language -eq 'en' -and $play.console -eq 'series-x' -and
        $play.menuStreamBudgetMiB -eq '4000' -and $play.menuCardBudgetMiB -eq '12288' -and
        $play.liveFrameMultiplier -and !$play.earlyInput -and $play.experimentalFoliage -and $play.pipelinePriority -and ($play.arguments -join ' ') -eq
        'run game_scarlett_master.exe --execute --lang en -- -skipToIIS') 'Honor F10 selections without pinning CLI controls'
    $diag = & $start -Mode Diagnostics -StateDirectory $state -DryRun | ConvertFrom-Json
    $prep = & $start -Mode Prepare -StateDirectory $state -DryRun | ConvertFrom-Json
    Assert-KtoTest ($LASTEXITCODE -eq 0 -and $diag.frameCapture -and $diag.memoryTrace -and $diag.writesLogs -and $diag.logLevel -eq 'info' -and
        !$prep.frameCapture -and !$prep.pipelinePriority -and $prep.experimentalFoliage -and ($prep.arguments -join ' ') -eq 'prepare-shaders <folder> --pipelines --lang en') 'Diagnostics and shader preparation'
    Write-KtoIniValues $menu '' ([ordered]@{experimental_foliage='0'; pipeline_priority='0'})
    $afterOff = & $start -StateDirectory $state -DryRun | ConvertFrom-Json
    Assert-KtoTest ($LASTEXITCODE -eq 0 -and !$afterOff.experimentalFoliage -and !$afterOff.pipelinePriority) 'F10 foliage and pipeline priority off on the next launch'
    Write-Host 'PASS  F10 profile and foliage selection preserved, English, budgets, diagnostics and shader preparation'

    $proSettings = Join-Path (Split-Path -Parent $settings) 'settings-ps5-pro.ini'
    Write-KtoIniValues $proSettings 'picture' ([ordered]@{language='ru'})
    Write-KtoIniValues $menu '' ([ordered]@{console='ps5-pro'})
    $pro = & $start -StateDirectory $state -DryRun | ConvertFrom-Json
    Assert-KtoTest ($LASTEXITCODE -eq 0 -and $pro.console -eq 'ps5-pro' -and $pro.language -eq 'ru') 'PS5 Pro selects its own saved settings'
    Write-KtoIniValues $menu '' ([ordered]@{console='series-s'})
    $seriesS = & $start -StateDirectory $state -DryRun | ConvertFrom-Json
    Assert-KtoTest ($LASTEXITCODE -eq 0 -and $seriesS.console -eq 'series-s' -and $seriesS.language -eq 'en') 'Series S uses the original settings after leaving PS5 Pro'
    Write-Host 'PASS  PS5 Pro and Series S keep their own settings across restart'
} finally {
    if ([IO.Directory]::Exists($test) -and [IO.Path]::GetDirectoryName($test) -eq $tempRoot -and
        [IO.Path]::GetFileName($test) -match '^kadrift-test-[a-f0-9]{32}$' -and
        !([IO.File]::GetAttributes($test) -band [IO.FileAttributes]::ReparsePoint)) {
        Remove-Item -LiteralPath $test -Recurse -Force
    }
}
