$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $RootDir

if (-not (Test-Path "apps\desktop\dist\index.html")) {
    Write-Host ">>> Building apps/desktop frontend..."
    Push-Location "apps\desktop"
    npm install
    npm run build
    Pop-Location
}

Write-Host ">>> Building whoosh-desktop.exe (release)..."
cargo build --release -p whoosh-desktop

$OutDir = Join-Path $RootDir "dist\windows\whoosh-desktop"
$ZipPath = Join-Path $RootDir "dist\windows\whoosh-windows-x64.zip"

if (Test-Path $OutDir) { Remove-Item -Recurse -Force $OutDir }
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
New-Item -ItemType Directory -Force -Path (Join-Path $OutDir "dist") | Out-Null

Copy-Item "target\release\whoosh-desktop.exe" (Join-Path $OutDir "whoosh-desktop.exe")
Copy-Item -Recurse -Force "apps\desktop\dist\*" (Join-Path $OutDir "dist")

Compress-Archive -Path "$OutDir\*" -DestinationPath $ZipPath -Force
Write-Host ">>> Windows portable bundle ready: $OutDir"
Write-Host ">>> Windows archive ready: $ZipPath"
