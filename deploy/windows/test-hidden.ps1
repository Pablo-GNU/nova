param([string]$Installer, [string]$Binary)
$ErrorActionPreference = 'Stop'
$testRoot = Join-Path $env:TEMP ('nova hidden test ' + [guid]::NewGuid().ToString('N'))
Write-Host "Test directory: $testRoot"
New-Item -ItemType Directory -Path $testRoot | Out-Null
$sourceDir = Join-Path $testRoot 'source with space'
New-Item -ItemType Directory -Path $sourceDir | Out-Null
$source = Join-Path $sourceDir 'nova-client.exe'
Copy-Item -LiteralPath $Binary -Destination $source
$root = Join-Path $testRoot 'install root'
$preview = & $Installer -BinPath $source -PairListen '127.0.0.1:7446' -Name 'test' -Root $root -Enable -DryRun 6>&1 | Out-String -Width 4096
if ($preview -notmatch 'wscript\.exe //B //NoLogo .*nova-client-hidden\.vbs') { throw "DryRun action missing: $preview" }
Write-Host 'DryRun action: PASS'
& $Installer -BinPath $source -PairListen '127.0.0.1:7446' -Name 'test "quoted"' -Root $root
$vbs = Join-Path $root 'nova\bin\nova-client-hidden.vbs'
if (-not (Test-Path -LiteralPath $vbs)) { throw 'Launcher missing' }
$content = Get-Content -LiteralPath $vbs -Raw
if ($content -notmatch 'Run\(cmd, 0, True\)' -or $content -notmatch 'WScript\.Quit rc') { throw 'Launcher does not wait and propagate exit code' }
if (-not $content.Contains('--name ""test \""quoted\""""')) { throw 'Quoted name missing from launcher' }
if ($content.Contains('--child')) { throw 'Unexpected child in default launcher' }
# Mock only the install-time home lookup; never start the real WSL child.
$global:lookupHome = '/root'
$global:lookupExit = 0
$global:lookupCalls = 0
function global:wsl.exe {
    $global:lookupCalls++
    if (($args -join '|') -ne '-d|Debian|-u|root|printenv|HOME') { throw "Unexpected WSL lookup arguments: $args" }
    $global:LASTEXITCODE = $global:lookupExit
    if ($global:lookupExit -eq 0) { $global:lookupHome }
}
foreach ($linuxHome in @('/root', '/srv/home/custom user')) {
    $global:lookupHome = $linuxHome
    & $Installer -BinPath $source -PairListen '127.0.0.1:7446' -Name 'test' -Root $root -WslChild 'wsl' -WslDistro 'Debian' -WslUser 'root'
    $childContent = Get-Content -LiteralPath $vbs -Raw
    $expected = '--child ""wsl"" --child-cmd ""wsl.exe"" --child-arg ""--cd"" --child-arg ""~"" --child-arg ""-d"" --child-arg ""Debian"" --child-arg ""-u"" --child-arg ""root"" --child-arg ""--"" --child-arg ""' + $linuxHome + '/.local/bin/nova-client"" --child-arg ""run"" --child-arg ""--stdio""'
    if (-not $childContent.Contains($expected)) { throw "Child arguments missing from launcher: $childContent" }
}
$global:lookupHome = "/srv/home/custom user`r`n"
& $Installer -BinPath $source -PairListen '127.0.0.1:7446' -Name 'test' -Root $root -WslChild 'wsl' -WslDistro 'Debian' -WslUser 'root'
$childContent = Get-Content -LiteralPath $vbs -Raw
if (-not $childContent.Contains('--child-arg ""/srv/home/custom user/.local/bin/nova-client""')) { throw 'CR/LF not trimmed from WSL home' }
$beforeFailure = Get-Content -LiteralPath $vbs -Raw
foreach ($invalidHome in @('', 'relative/home')) {
    $global:lookupHome = $invalidHome
    $rejected = $false
    try { & $Installer -BinPath $source -PairListen '127.0.0.1:7446' -Name 'test' -Root $root -WslChild 'wsl' -WslDistro 'Debian' -WslUser 'root' } catch { $rejected = $_.Exception.Message -match 'WSL.*home' }
    if (-not $rejected) { throw "Invalid WSL home was not clearly rejected: $invalidHome" }
    if ((Get-Content -LiteralPath $vbs -Raw) -ne $beforeFailure) { throw 'Invalid home changed the launcher' }
}
$global:lookupExit = 1
$rejected = $false
try { & $Installer -BinPath $source -PairListen '127.0.0.1:7446' -Name 'test' -Root $root -WslChild 'wsl' -WslDistro 'Debian' -WslUser 'root' } catch { $rejected = $_.Exception.Message -match 'WSL.*home' }
if (-not $rejected) { throw 'Failed WSL home lookup was not clearly rejected' }
if ((Get-Content -LiteralPath $vbs -Raw) -ne $beforeFailure) { throw 'Failed lookup changed the launcher' }
$calls = $global:lookupCalls
& $Installer -BinPath $source -PairListen '127.0.0.1:7446' -Name 'test' -Root $root -WslChild 'wsl' -WslDistro 'Debian' -WslUser 'wsl' -WslClientPath '/opt/nova client'
if ($global:lookupCalls -ne $calls) { throw 'Explicit path unexpectedly queried WSL' }
$childContent = Get-Content -LiteralPath $vbs -Raw
if (-not $childContent.Contains('--child-arg ""/opt/nova client""')) { throw 'Custom WSL client path missing' }
foreach ($missing in @('distro', 'user')) {
    $rejected = $false
    try {
        if ($missing -eq 'distro') { & $Installer -BinPath $source -PairListen '127.0.0.1:7446' -Root $root -WslChild 'wsl' -WslUser 'wsl' }
        else { & $Installer -BinPath $source -PairListen '127.0.0.1:7446' -Root $root -WslChild 'wsl' -WslDistro 'Debian' }
    } catch { $rejected = $true }
    if (-not $rejected) { throw "Missing WSL $missing was accepted" }
}
Write-Host 'WSL child launcher: PASS'
$exe = Join-Path $root 'nova\bin\nova-client.exe'
$state = Join-Path $testRoot 'uninitialized state'
foreach ($case in @(@('fingerprint', 1), @('status', 0))) {
    $cmd = '"' + $exe + '" --state-dir "' + $state + '" ' + $case[0]
    $variant = $content -replace '(?m)^cmd = .*$', ('cmd = "' + $cmd.Replace('"', '""') + '"')
    $variantPath = Join-Path $testRoot ($case[0] + '.vbs')
    Set-Content -LiteralPath $variantPath -Value $variant -Encoding Unicode
    $process = Start-Process -FilePath 'wscript.exe' -ArgumentList ('//B //NoLogo "' + $variantPath + '"') -Wait -PassThru
    $actual = $process.ExitCode
    Write-Host "$($case[0]): exit $actual (expected $($case[1]))"
    if ($actual -ne $case[1]) { throw 'Wrong propagated exit code' }
}

# Exercise the generated hidden launcher and path-scoped stop without the real task.
$other = Join-Path $sourceDir 'nova-client.exe'
$otherState = Join-Path $testRoot 'other state'
$cmd = '"' + $exe + '" --state-dir "' + $state + '" run --pair-listen 127.0.0.1:0'
$variant = $content -replace '(?m)^cmd = .*$', ('cmd = "' + $cmd.Replace('"', '""') + '"')
$variantPath = Join-Path $testRoot 'long-lived.vbs'
Set-Content -LiteralPath $variantPath -Value $variant -Encoding Unicode
$wrapper = $null
$otherProcess = $null
try {
    $wrapper = Start-Process wscript.exe -ArgumentList ('//B //NoLogo "' + $variantPath + '"') -PassThru
    $otherProcess = Start-Process $other -ArgumentList ('--state-dir "' + $otherState + '" run --pair-listen 127.0.0.1:0') -PassThru
    $deadline = (Get-Date).AddSeconds(10)
    do {
        $target = @(Get-Process nova-client -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe })
        if ($target.Count -gt 0 -and -not $otherProcess.HasExited) { break }
        Start-Sleep -Milliseconds 100
        $otherProcess.Refresh()
    } while ((Get-Date) -lt $deadline)
    if ($target.Count -eq 0 -or $otherProcess.HasExited) { throw 'Test clients did not start' }
    . (Join-Path (Split-Path $Installer) 'common.ps1')
    Stop-NovaClient -ExePath $exe -SkipTask
    if (@(Get-Process nova-client -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe }).Count -ne 0) { throw 'Target client still running' }
    $otherProcess.Refresh()
    if ($otherProcess.HasExited) { throw 'Unrelated client was stopped' }
    Stop-NovaClient -ExePath $other -SkipTask
    $otherProcess.WaitForExit()
    Write-Host 'Path-scoped stop: PASS (unrelated client preserved, then stopped)'
} finally {
    if ($null -ne $wrapper -and -not $wrapper.HasExited) { Stop-Process -Id $wrapper.Id -ErrorAction SilentlyContinue }
    if ($null -ne $otherProcess -and -not $otherProcess.HasExited) { Stop-Process -Id $otherProcess.Id -ErrorAction SilentlyContinue }
    Get-Process nova-client -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $exe } | Stop-Process -ErrorAction SilentlyContinue
}
