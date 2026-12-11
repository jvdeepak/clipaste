param(
    [Parameter(Mandatory = $true)]
    [ValidatePattern('^[A-Za-z0-9][A-Za-z0-9_.@-]*$')]
    [string]$HostAlias
)
$ErrorActionPreference = 'Stop'
$directory = "$env:LOCALAPPDATA\clipaste"
$native = Join-Path $directory 'ClipasteTray.exe'
if (-not (Test-Path -LiteralPath $native)) { throw 'Install the Windows desktop setup wizard first.' }
$setup = Start-Process $native -ArgumentList @('--configure-host', $HostAlias) -WindowStyle Hidden -PassThru -Wait
if ($setup.ExitCode -ne 0) { throw "Clipaste could not configure the host. See $directory\setup.log." }
Start-Process $native -ArgumentList '--background' -WindowStyle Hidden
Write-Host "Private bridge configured for $HostAlias. Images expire after 24 hours. Review /hooks once in remote Codex."
