[CmdletBinding()]
param(
    [string]$Root = $env:LOCALAPPDATA,
    [switch]$PurgeState
)
Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'
if ([string]::IsNullOrWhiteSpace($Root)) { throw 'Root must not be empty' }
$base = Join-Path $Root 'nova'
$exe = Join-Path (Join-Path $base 'bin') 'nova-client.exe'
$launcher = Join-Path (Join-Path $base 'bin') 'nova-client-hidden.vbs'
$state = Join-Path $base 'state'
$task = Get-ScheduledTask -TaskName 'nova-client' -ErrorAction SilentlyContinue
if ($null -ne $task) {
    Stop-ScheduledTask -TaskName 'nova-client' -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName 'nova-client' -Confirm:$false
}
if (Test-Path -LiteralPath $exe) { Remove-Item -LiteralPath $exe -Force }
if (Test-Path -LiteralPath $launcher) { Remove-Item -LiteralPath $launcher -Force }
if ($PurgeState -and (Test-Path -LiteralPath $state)) { Remove-Item -LiteralPath $state -Recurse -Force }
if (-not $PurgeState) { Write-Host "State retained: $state" }
Write-Host 'Remove any temporary pairing firewall rule separately as administrator.'
