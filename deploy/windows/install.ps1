[CmdletBinding()]
param(
    [Parameter(Mandatory=$true)][string]$BinPath,
    [Parameter(Mandatory=$true)][string]$PairListen,
    [string]$Name = $env:COMPUTERNAME,
    [string]$Root = $env:LOCALAPPDATA,
    [string]$WslChild,
    [string]$WslDistro,
    [string]$WslUser,
    [string]$WslClientPath,
    [switch]$Enable,
    [switch]$DryRun
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

if (-not (Test-Path -LiteralPath $BinPath -PathType Leaf)) { throw "Binary not found: $BinPath" }
if ([string]::IsNullOrWhiteSpace($Root) -or [string]::IsNullOrWhiteSpace($Name)) { throw 'Root and Name must not be empty' }
if ($PSBoundParameters.ContainsKey('WslChild')) {
    if ([string]::IsNullOrWhiteSpace($WslChild) -or [string]::IsNullOrWhiteSpace($WslDistro) -or [string]::IsNullOrWhiteSpace($WslUser)) { throw 'WslChild requires a non-empty name, WslDistro and WslUser' }
    if (-not $PSBoundParameters.ContainsKey('WslClientPath')) {
        try {
            $wslHome = @(& wsl.exe -d $WslDistro -u $WslUser -- printenv HOME)
            if ($LASTEXITCODE -ne 0 -or $wslHome.Count -ne 1) { throw 'Invalid or missing home directory' }
            $homePath = $wslHome[0].TrimEnd([char[]]"`r`n")
            if ([string]::IsNullOrWhiteSpace($homePath) -or -not $homePath.StartsWith('/')) { throw 'Invalid or missing home directory' }
            $WslClientPath = $homePath.TrimEnd('/') + '/.local/bin/nova-client'
        } catch { throw "Unable to determine WSL home for distro '$WslDistro', user '$WslUser'; check WSL or specify -WslClientPath. $_" }
    }
    if ([string]::IsNullOrWhiteSpace($WslClientPath)) { throw 'WslClientPath must not be empty' }
}
$endpoint = $PairListen -match '^(?:\[[^\]]+\]|[^:]+):([0-9]+)$'
if (-not $endpoint) { throw 'PairListen must be an address and TCP port' }
$port = [int]$Matches[1]
if ($port -lt 1 -or $port -gt 65535) { throw 'PairListen port must be between 1 and 65535' }
$base = Join-Path $Root 'nova'
$binDir = Join-Path $base 'bin'
$state = Join-Path $base 'state'
$exe = Join-Path $binDir 'nova-client.exe'
$launcher = Join-Path $binDir 'nova-client-hidden.vbs'
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
$systemSid = 'S-1-5-18'

Write-Host "Install $BinPath -> $exe; secure state directory $state"
if (-not $DryRun) {
    New-Item -ItemType Directory -Force -Path $binDir, $state | Out-Null
    # Refuse reparse points: recursive ACL repair must not escape the state tree.
    $items = @(Get-Item -LiteralPath $state -Force) + @(Get-ChildItem -LiteralPath $state -Force -Recurse)
    foreach ($item in $items) {
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { throw "Reparse point in state: $($item.FullName)" }
    }
    & icacls.exe $state /inheritance:r | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'icacls inheritance removal failed' }
    # Remove all explicit entries, including stale grants, before adding the two required SIDs.
    $acl = Get-Acl -LiteralPath $state
    $principals = @($acl.Access | ForEach-Object { $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value } | Select-Object -Unique)
    foreach ($principal in $principals) {
        & icacls.exe $state /remove "*$principal" | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "icacls removal failed: $principal" }
    }
    & icacls.exe $state /grant "*${sid}:(OI)(CI)F" "*${systemSid}:(OI)(CI)F" | Out-Host
    if ($LASTEXITCODE -ne 0) { throw 'icacls grant failed' }
    # Existing keys may have explicit ACLs: reset descendants to the protected inheritance.
    foreach ($item in $items | Select-Object -Skip 1) {
        & icacls.exe $item.FullName /reset | Out-Host
        if ($LASTEXITCODE -ne 0) { throw "icacls reset failed: $($item.FullName)" }
    }
    foreach ($item in $items) {
        $acl = Get-Acl -LiteralPath $item.FullName
        if ($item.FullName -eq $state -and -not $acl.AreAccessRulesProtected) { throw 'State ACL still inherits' }
        $seen = @{}
        foreach ($rule in $acl.Access) {
            $principal = $rule.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value
            if ($principal -ne $sid -and $principal -ne $systemSid) { throw "Unexpected ACL principal $principal on $($item.FullName)" }
            if ($rule.AccessControlType -ne [Security.AccessControl.AccessControlType]::Allow -or ($rule.FileSystemRights -band [Security.AccessControl.FileSystemRights]::FullControl) -ne [Security.AccessControl.FileSystemRights]::FullControl) { throw "Unexpected ACL rights on $($item.FullName)" }
            $seen[$principal] = $true
        }
        if (-not $seen.ContainsKey($sid) -or -not $seen.ContainsKey($systemSid)) { throw "Missing ACL grant on $($item.FullName)" }
    }
    $isolated = [IO.Path]::GetFullPath($Root).TrimEnd('\') -ne [IO.Path]::GetFullPath($env:LOCALAPPDATA).TrimEnd('\')
    Stop-NovaClient -ExePath $exe -SkipTask:$isolated
    Copy-Item -LiteralPath $BinPath -Destination $exe -Force
}

# Windows command-line quoting, including backslashes before quotes and at the end.
function Quote-Argument([string]$value) {
    return '"' + [regex]::Replace($value, '(\\*)"|(\\+)$', { param($m) if ($m.Groups[2].Success) { return $m.Groups[2].Value * 2 }; return ($m.Groups[1].Value * 2) + '\"' }) + '"'
}
$argsLine = '--state-dir ' + (Quote-Argument $state) + ' run --pair-listen ' + (Quote-Argument $PairListen) + ' --name ' + (Quote-Argument $Name)
if ($PSBoundParameters.ContainsKey('WslChild')) {
    $argsLine += ' --child ' + (Quote-Argument $WslChild) + ' --child-cmd ' + (Quote-Argument 'wsl.exe')
    foreach ($arg in @('--cd', '~', '-d', $WslDistro, '-u', $WslUser, '--', $WslClientPath, 'run', '--stdio')) {
        $argsLine += ' --child-arg ' + (Quote-Argument $arg)
    }
    Write-Host "Configured WSL child: $Name/$WslChild (distro $WslDistro, user $WslUser)"
}
$command = (Quote-Argument $exe) + ' ' + $argsLine
# A VBScript literal represents each embedded quote by two quotes.
$literal = $command.Replace('"', '""')
$script = @"
Option Explicit
Dim cmd, rc
cmd = "$literal"
rc = CreateObject("WScript.Shell").Run(cmd, 0, True)
WScript.Quit rc
"@
if (-not $DryRun) { Set-Content -LiteralPath $launcher -Value $script -Encoding Unicode }
$actionArgs = '//B //NoLogo ' + (Quote-Argument $launcher)
if ($Enable) {
    Write-Host "Register and start logon task nova-client: wscript.exe $actionArgs"
    if (-not $DryRun) {
        $user = [Security.Principal.WindowsIdentity]::GetCurrent().Name
        $action = New-ScheduledTaskAction -Execute 'wscript.exe' -Argument $actionArgs
        $trigger = New-ScheduledTaskTrigger -AtLogOn -User $user
        $settings = New-ScheduledTaskSettingsSet -Hidden -RestartCount 999 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
        $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel Limited
        Register-ScheduledTask -TaskName 'nova-client' -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force | Out-Null
        Start-ScheduledTask -TaskName 'nova-client'
    }
} else { Write-Host 'No task registered or started; rerun with -Enable when ready.' }

$quotedExe = $exe.Replace("'", "''")
Write-Host 'Temporarily allow pairing in an Administrator PowerShell:'
Write-Host "New-NetFirewallRule -DisplayName 'nova-client pairing' -Direction Inbound -Action Allow -Profile Private -Protocol TCP -LocalPort $port -Program '$quotedExe' -RemoteAddress 192.0.2.20"
Write-Host "Remove after pairing: Remove-NetFirewallRule -DisplayName 'nova-client pairing'"
Write-Host 'Pair immediately, compare fingerprints, then remove the rule. The listener closes after binding; the client dials core outbound.'
