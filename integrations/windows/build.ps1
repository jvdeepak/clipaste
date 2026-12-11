param(
    [string]$InnoCompiler = "${env:ProgramFiles(x86)}\Inno Setup 6\ISCC.exe",
    [switch]$SkipInstaller
)
$ErrorActionPreference = 'Stop'
$root = [IO.Path]::GetFullPath("$PSScriptRoot\..\..")
$output = Join-Path $root 'target\desktop'
New-Item -ItemType Directory -Force -Path $output | Out-Null
Push-Location $root
try {
    cargo build --locked --release --features windows-tray --bins
    if ($LASTEXITCODE -ne 0) { throw 'Rust desktop compilation failed.' }
} finally { Pop-Location }
Copy-Item -LiteralPath "$root\target\release\clipaste-tray.exe" -Destination "$output\ClipasteTray.exe"
Copy-Item -LiteralPath "$root\target\release\clipaste.exe" -Destination "$output\clipaste.exe"
$test = Start-Process "$output\ClipasteTray.exe" -ArgumentList '--self-test' -WindowStyle Hidden -PassThru -Wait
if ($test.ExitCode -ne 0) { throw 'Desktop self-test failed.' }
if (-not $SkipInstaller) {
    & $InnoCompiler "/DBuildDir=$output" "$PSScriptRoot\setup.iss"
    if ($LASTEXITCODE -ne 0) { throw 'Installer compilation failed.' }
    Get-FileHash "$output\installer\*.exe" -Algorithm SHA256
}
