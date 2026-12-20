#requires -Version 5.1
[CmdletBinding()]
param(
    [Alias('Profile')][ValidateSet('Release','Debug','Diag')][string]$Configuration = 'Release',
    [switch]$RequireBinaries,
    [switch]$WithRedistributables
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $root 'dist'
$destination = Join-Path $dist $Configuration
$build = Join-Path $root ('target\' + $Configuration.ToLowerInvariant())

# Never walk the source runtime. It can contain local paths, saves, logs or downloads.
$files = [ordered]@{}
foreach ($relative in 'Kadrift.cmd','Diagnostics.cmd','Prepare-Shaders.cmd','bin\Config.ps1','bin\recommended.ini','bin\Run.ps1') {
    $files[$relative] = Join-Path (Join-Path $root 'runtime') $relative
}

$missing = @()
$exe = Join-Path $build 'larp.exe'
if ([IO.File]::Exists($exe)) { $files['bin\larp.exe'] = $exe }
else { $missing += "target\$($Configuration.ToLowerInvariant())\larp.exe" }

foreach ($dll in 'D3D12Core.dll','d3d12SDKLayers.dll') {
    $source = Join-Path $root "D3D12\$dll"
    if ([IO.File]::Exists($source)) { $files["bin\D3D12\$dll"] = $source }
    elseif ($dll -eq 'D3D12Core.dll') { $missing += "D3D12\$dll" }
}
if ($WithRedistributables) {
    foreach ($dll in 'amd_fidelityfx_loader_dx12.dll','amd_fidelityfx_upscaler_dx12.dll',
        'amd_fidelityfx_framegeneration_dx12.dll') {
        $files["bin\fsr\$dll"] = Join-Path $root "target\vendor\fsr\$dll"
    }
    foreach ($dll in 'libxess.dll','libxess_fg.dll','libxell.dll') {
        $path = Join-Path $root "target\vendor\xess\$dll"
        if (![IO.File]::Exists($path)) { throw "Missing XeSS runtime file: $dll" }
        $signature = Get-AuthenticodeSignature -LiteralPath $path
        if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'Intel Corporation') {
            throw "XeSS runtime must be signed by Intel: $dll"
        }
        $files["bin\xess\$dll"] = $path
    }
    $files['licenses\Intel-XeSS.txt'] = Join-Path $root 'target\vendor\xess\LICENSE.txt'
    foreach ($locale in 'en.json','ru.json') {
        $files["bin\locales\$locale"] = Join-Path $root "locales\$locale"
    }
    $files['bin\SDL3.dll'] = Join-Path $root 'target\vendor\sdl\SDL3.dll'
    $files['licenses\AMD-FSR.md'] = Join-Path $root 'target\vendor\fsr\LICENSE.md'
    $files['licenses\AMD-FSR-Third-Party.md'] = Join-Path $root 'target\vendor\fsr\THIRD-PARTY-NOTICES.md'
    $files['licenses\Rust-dependencies.txt'] = Join-Path $root 'target\vendor\Rust-dependencies.txt'
    $files['licenses\VI-Ultrawide.txt'] = Join-Path $root 'crates\larp-ultrawide\LICENSE'
    $files['licenses\SDL.txt'] = Join-Path $root 'target\vendor\sdl\LICENSE.txt'
    $files['licenses\Microsoft-D3D12.txt'] = Join-Path $root 'D3D12\LICENSE.txt'
    $files['LICENSE'] = Join-Path $root 'LICENSE'
    $files['CREDITS.md'] = Join-Path $root 'CREDITS.md'
    $files['NOTICE.md'] = Join-Path $root 'NOTICE.md'
    $files['licenses\libdeflate.txt'] = Join-Path $root 'third-party\libdeflate-1.27\COPYING'
    $files['licenses\Opus.txt'] = Join-Path $root 'third-party\opus-1.5.2\COPYING'
    $files['QUICKSTART.md'] = Join-Path $root 'QUICKSTART.md'
    $files['RELEASE-NOTES.md'] = Join-Path $root 'RELEASE-NOTES.md'
}
if ($missing.Count) {
    $message = "Incomplete runtime. Missing $($missing -join ', ')."
    if ($RequireBinaries) { throw $message }
    Write-Warning "$message Launcher checks and dry runs are available."
}

# Only precompiled replacements with matching public shader sources are eligible.
$shaderDir = Join-Path $root 'target\shader-replace'
if ([IO.Directory]::Exists($shaderDir)) {
    $sources = Join-Path $root 'shaders\replace'
    foreach ($shader in Get-ChildItem -LiteralPath $sources -File -Filter '*.hlsl') {
        $base = $shader.BaseName
        if ($base -cnotmatch '^[0-9a-f]{16}\.(compute|pixel|vertex|mesh)$') { continue }
        $binary = Join-Path $shaderDir "$base.dxil"
        if (![IO.File]::Exists($binary)) { continue }
        $files["bin\shader-replace\$base.dxil"] = $binary
        foreach ($ext in 'views','interface') {
            $sidecar = Join-Path $sources "$base.$ext"
            if ([IO.File]::Exists($sidecar)) { $files["bin\shader-replace\$base.$ext"] = $sidecar }
        }
    }
}

# Do not follow junctions out of the public tree or mix an old package into this one.
function Assert-KtoPlainPath([string]$Path) {
    while ($Path -and $Path -ne $root) {
        if (Test-Path -LiteralPath $Path) {
            if ([IO.File]::GetAttributes($Path) -band [IO.FileAttributes]::ReparsePoint) {
                throw "Refusing a linked path: $Path"
            }
        }
        $Path = [IO.Path]::GetDirectoryName($Path)
    }
}
Assert-KtoPlainPath $destination
foreach ($source in $files.Values) {
    Assert-KtoPlainPath $source
    if (![IO.File]::Exists($source)) { throw "Missing runtime file: $source" }
}
if ([IO.Directory]::Exists($destination)) {
    $pending = [Collections.Generic.Stack[string]]::new()
    $pending.Push($destination)
    while ($pending.Count) {
        foreach ($item in Get-ChildItem -LiteralPath $pending.Pop() -Force) {
            if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                throw "Refusing a link inside $destination."
            }
            if ($item.PSIsContainer) { $pending.Push($item.FullName) }
            elseif (!$files.Contains($item.FullName.Substring($destination.Length + 1))) {
                throw "Unexpected files in $destination. Use a clean staging directory."
            }
        }
    }
}
foreach ($entry in $files.GetEnumerator()) {
    $outFile = Join-Path $destination $entry.Key
    [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($outFile))
    [IO.File]::Copy($entry.Value, $outFile, $true)
}
[pscustomobject]@{
    configuration = $Configuration
    directory = $destination
    files = $files.Count
    missing = $missing
}
