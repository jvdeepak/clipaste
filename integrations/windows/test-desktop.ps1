param([string]$Binary = "$PSScriptRoot\..\..\target\desktop\ClipasteTray.exe")
$ErrorActionPreference = 'Stop'
$resolved = (Resolve-Path -LiteralPath $Binary).Path
$test = Start-Process -FilePath $resolved -ArgumentList '--self-test' -PassThru -Wait
if ($test.ExitCode -ne 0) { throw 'The Rust desktop self-test failed.' }
'PASS: saved host configuration, F12 and keypad Delete identification, screenshot selection, archive, and single clipboard guard.'
