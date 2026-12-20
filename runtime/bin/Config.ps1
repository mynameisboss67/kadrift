#requires -Version 5.1

function Get-KtoStatePath([string]$Override) {
    if ($Override) { return $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Override) }
    $appData = [Environment]::GetFolderPath('LocalApplicationData')
    $current = Join-Path $appData 'Kadrift'
    $previous = Join-Path $appData 'Kto-toraner'
    if (![IO.Directory]::Exists($current) -and [IO.Directory]::Exists($previous)) {
        return $previous
    }
    return $current
}

function Read-KtoGameDirectory([string]$StatePath) {
    $path = Join-Path $StatePath 'game-dir.txt'
    if ([IO.File]::Exists($path)) { return [IO.File]::ReadAllText($path).Trim() }

    $previous = Join-Path $StatePath 'launcher.json'
    if ([IO.File]::Exists($previous)) {
        $saved = [IO.File]::ReadAllText($previous) | ConvertFrom-Json -ErrorAction Stop
        if ($saved.PSObject.Properties['gameDirectory'] -and $saved.gameDirectory -is [string]) {
            return $saved.gameDirectory
        }
    }
    return ''
}

function Write-KtoText([string]$Path, [string]$Text) {
    $dir = [IO.Path]::GetDirectoryName($Path)
    [void][IO.Directory]::CreateDirectory($dir)
    $tmp = Join-Path $dir ([IO.Path]::GetRandomFileName())
    try {
        [IO.File]::WriteAllText($tmp, $Text, [Text.UTF8Encoding]::new($false))
        # Windows PowerShell 5.1 converts $null to an empty backup file name.
        if ([IO.File]::Exists($Path)) { [IO.File]::Replace($tmp, $Path, [NullString]::Value) }
        else { [IO.File]::Move($tmp, $Path) }
    } finally {
        if ([IO.File]::Exists($tmp)) { [IO.File]::Delete($tmp) }
    }
}

function Get-KtoDedicatedMemory {
    # Use the driver's 64-bit value. Win32_VideoController.AdapterRAM can wrap at 4 GiB.
    $drivers = @(Get-CimInstance Win32_VideoController -ErrorAction SilentlyContinue |
        Where-Object { $_.PNPDeviceID -like 'PCI\*' -and $_.ConfigManagerErrorCode -eq 0 })
    # Windows chooses the process adapter. Avoid guessing with multiple adapters.
    if ($drivers.Count -ne 1) { return [uint64]0 }
    $path = 'HKLM:\SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}'
    $adapters = @(Get-ChildItem -LiteralPath $path -ErrorAction SilentlyContinue |
        Where-Object { $_.PSChildName -match '^\d{4}$' } |
        ForEach-Object { Get-ItemProperty -LiteralPath $_.PSPath -ErrorAction SilentlyContinue } |
        Where-Object { $_.PSObject.Properties['DriverDesc'] -and $_.DriverDesc -eq $drivers[0].Name -and
            $_.PSObject.Properties['HardwareInformation.qwMemorySize'] })
    if ($adapters.Count -ne 1) { return [uint64]0 }
    $value = $adapters[0].'HardwareInformation.qwMemorySize'
    if ($value -is [byte[]] -and $value.Length -eq 8) { return [BitConverter]::ToUInt64($value, 0) }
    if ($value -is [long] -or $value -is [uint64]) {
        if ($value -gt 0) { return [uint64]$value }
    }
    return [uint64]0
}

function Resolve-KtoConsole([string]$Requested, [uint64]$DedicatedBytes) {
    if ($Requested -ne 'auto') { return $Requested }
    if ($DedicatedBytes -ge 12GB) { return 'series-x' }
    return 'series-s'
}

function Resolve-KtoTitle([string]$Directory) {
    if (!$Directory) { throw 'Run Kadrift.cmd and enter the folder containing game_scarlett_master.exe.' }
    $folder = Get-Item -LiteralPath $Directory -ErrorAction Stop
    if ($folder -isnot [IO.DirectoryInfo]) { throw 'The title location must be a folder.' }
    $title = Join-Path $folder.FullName 'game_scarlett_master.exe'
    if (!(Test-Path -LiteralPath $title -PathType Leaf)) {
        throw 'That folder does not contain game_scarlett_master.exe.'
    }
    return $title
}

function Get-KtoSettingsPath([string]$StatePath) {
    return Join-Path $StatePath 'data\7952987A\settings.ini'
}

function Get-KtoMenuPath([string]$StatePath) {
    return Join-Path (Split-Path -Parent (Get-KtoSettingsPath $StatePath)) 'menu_style.ini'
}

function Initialize-KtoSettings([string]$StatePath, [ValidateSet('en','ru')][string]$Language = 'en') {
    $file = Get-KtoSettingsPath $StatePath
    if (Test-Path -LiteralPath $file) { return }
    [void][IO.Directory]::CreateDirectory((Split-Path -Parent $file))
    $preset = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'recommended.ini'))
    $preset = [regex]::Replace($preset, '(?m)^language = en(?=\r?$)', "language = $Language")
    try {
        $stream = [IO.File]::Open($file, 'CreateNew', 'Write')
    } catch [IO.IOException] {
        if (Test-Path -LiteralPath $file -PathType Leaf) { return }
        throw
    }
    try {
        $data = [Text.UTF8Encoding]::new($false).GetBytes($preset)
        $stream.Write($data, 0, $data.Length)
    } finally { $stream.Dispose() }

    $menu = Get-KtoMenuPath $StatePath
    if (![IO.File]::Exists($menu)) {
        try {
            $stream = [IO.File]::Open($menu, 'CreateNew', 'Write')
            try {
                $panel = [Text.Encoding]::ASCII.GetBytes("style = new`r`nperf_overlay = mini`r`n")
                $stream.Write($panel, 0, $panel.Length)
            } finally { $stream.Dispose() }
        } catch [IO.IOException] {
            if (![IO.File]::Exists($menu)) { throw }
        }
    }
}

function Get-KtoIniMatches([string]$Text, [string]$Key) {
    return [regex]::Matches($Text, '(?m)^[ \t]*' + [regex]::Escape($Key) +
        '[ \t]*=[ \t]*([^;#\r\n]*?)[ \t]*(?=[;#\r\n]|$)')
}

function Read-KtoIniValue([string]$File, [string]$Key) {
    if (![IO.File]::Exists($File)) { return '' }
    $entries = @(Get-KtoIniMatches ([IO.File]::ReadAllText($File)) $Key)
    if (!$entries.Count) { return '' }
    return $entries[-1].Groups[1].Value
}

function Write-KtoIniValues([string]$File, [string]$Section, $Values) {
    if (!$Values.Count) { return }
    $previous = if ([IO.File]::Exists($File)) { [IO.File]::ReadAllText($File) } else { '' }
    $text = $previous
    $newline = if ($text.Contains("`r`n")) { "`r`n" } else { "`n" }
    foreach ($key in $Values.Keys) {
        $entries = @(Get-KtoIniMatches $text $key)
        $replacement = [string]$Values[$key]
        if ($entries.Count) {
            $value = $entries[-1].Groups[1]
            if ($value.Value -cne $replacement) {
                $text = $text.Remove($value.Index, $value.Length).Insert($value.Index, $replacement)
            }
        } else {
            $line = "$key = $replacement"
            if ($Section) {
                $header = [regex]::Match($text, '(?m)^[ \t]*\[' + [regex]::Escape($Section) + '\][ \t]*(?=\r?$)')
                if ($header.Success) { $text = $text.Insert($header.Index + $header.Length, $newline + $line) }
                else { $text = "[$Section]$newline$line$newline$text" }
            } else {
                if ($text -and !$text.EndsWith("`n")) { $text += $newline }
                $text += $line + $newline
            }
        }
    }
    if ($text -cne $previous) { Write-KtoText $File $text }
}

function Test-KtoRunnerActive {
    return [bool](Get-Process -Name larp -ErrorAction SilentlyContinue)
}

function Get-KtoMissingRuntime {
    foreach ($name in 'larp.exe','D3D12\D3D12Core.dll') {
        if (![IO.File]::Exists((Join-Path $PSScriptRoot $name))) { $name }
    }
}
