#requires -Version 5.1

function Update-KadriftCache([string]$CacheRoot, [long]$BudgetBytes = 6GB) {
    if (![IO.Directory]::Exists($CacheRoot)) { return }
    $root = [IO.DirectoryInfo]::new($CacheRoot)
    if ($root.Attributes -band [IO.FileAttributes]::ReparsePoint) { return }
    $drive = [IO.DriveInfo]::new($root.Root.FullName)
    if (!$drive.IsReady) { return }
    $free = $drive.AvailableFreeSpace
    $now = [DateTime]::UtcNow
    $stamp = [IO.FileInfo]::new((Join-Path $root.FullName '.kadrift-cache-prune'))
    if ($free -ge 8GB -and $stamp.Exists -and $stamp.LastWriteTimeUtc -gt $now.AddDays(-1)) { return }

    $size = [long]0
    $stale = [System.Collections.Generic.List[IO.FileInfo]]::new()
    $cutoff = $now.AddDays(-1)
    if ($free -lt 8GB) { $cutoff = $now.AddHours(-2) }
    foreach ($entry in @(@('shaders', '^[0-9a-f]{62}$'), @('pipelines\blobs', '^[0-9a-f]{30}$'))) {
        $folder = [IO.DirectoryInfo]::new((Join-Path $root.FullName $entry[0]))
        if (!$folder.Exists -or ($folder.Attributes -band [IO.FileAttributes]::ReparsePoint) -or
            ($folder.Parent.Attributes -band [IO.FileAttributes]::ReparsePoint)) { continue }
        foreach ($shard in $folder.EnumerateDirectories()) {
            if ($shard.Name -notmatch '^[0-9a-f]{2}$' -or ($shard.Attributes -band [IO.FileAttributes]::ReparsePoint)) { continue }
            foreach ($file in $shard.EnumerateFiles()) {
                if ($file.Name -notmatch $entry[1] -or ($file.Attributes -band [IO.FileAttributes]::ReparsePoint)) { continue }
                $size += $file.Length
                if ($file.LastWriteTimeUtc -lt $cutoff) { $stale.Add($file) }
            }
        }
    }

    $shortfall = [math]::Max([long]0, 8GB - $free)
    $goal = [math]::Min($BudgetBytes, [math]::Max([long]0, $size - $shortfall))
    if ($size -gt $goal) {
        foreach ($file in ($stale | Sort-Object LastWriteTimeUtc)) {
            if ($size -le $goal) { break }
            if (!$file.Exists) { continue }
            $length = $file.Length
            try { $file.Delete(); $size -= $length }
            catch [IO.IOException] { continue }
            catch [UnauthorizedAccessException] { continue }
        }
    }
    if (!$stamp.Exists -or !($stamp.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
        [IO.File]::WriteAllText($stamp.FullName, '')
    }
}
