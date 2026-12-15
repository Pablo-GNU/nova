function Stop-NovaClient {
    param([Parameter(Mandatory=$true)][string]$ExePath, [switch]$SkipTask)

    if (-not $SkipTask) {
        $task = Get-ScheduledTask -TaskName 'nova-client' -ErrorAction SilentlyContinue
        if ($null -ne $task -and $task.State -eq 'Running') {
            Stop-ScheduledTask -TaskName 'nova-client'
        }
    }
    $path = [IO.Path]::GetFullPath($ExePath)
    $processes = @(Get-Process -Name 'nova-client' -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $path })
    foreach ($process in $processes) {
        try { Stop-Process -Id $process.Id -Force -ErrorAction Stop }
        catch { if (-not $process.HasExited) { throw "Unable to stop nova-client at ${path}: $_" } }
    }
    $deadline = [Diagnostics.Stopwatch]::StartNew()
    foreach ($process in $processes) {
        $remaining = [Math]::Max(0, 10000 - [int]$deadline.ElapsedMilliseconds)
        if (-not $process.WaitForExit($remaining)) { throw "nova-client at $path is still running after 10 seconds" }
    }
}
