param(
    [switch]$NoKill
)

$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $RootDir

if (-not $NoKill) {
    Write-Host ">>> Stopping any running whoosh-desktop / whoosh-signaling processes..."
    Get-Process -Name "whoosh-desktop", "whoosh-signaling" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
}

Write-Host ">>> [1/5] Cleaning & building apps/desktop frontend..."
if (Test-Path "apps\desktop\dist") {
    Remove-Item -Recurse -Force "apps\desktop\dist"
}
Push-Location "apps\desktop"
if (-not (Test-Path "node_modules")) {
    npm install
}
npm run build
Pop-Location
if (-not (Test-Path "apps\desktop\dist\index.html")) {
    throw "apps\desktop\dist\index.html not generated!"
}

if (Test-Path "apps\web\package.json") {
    Write-Host ">>> [2/5] Cleaning & building apps/web frontend..."
    if (Test-Path "apps\web\dist") {
        Remove-Item -Recurse -Force "apps\web\dist"
    }
    Push-Location "apps\web"
    if (-not (Test-Path "node_modules")) {
        npm install
    }
    npm run build
    Pop-Location
} else {
    Write-Host ">>> [2/5] Skipping apps/web (no package.json)"
}

Write-Host ">>> [3/5] Building full Rust workspace (release)..."
cargo build --release --workspace

Write-Host ">>> [4/5] Syncing fresh apps/desktop/dist -> target/release/dist..."
$ReleaseDist = Join-Path $RootDir "target\release\dist"
if (Test-Path $ReleaseDist) {
    Remove-Item -Recurse -Force $ReleaseDist
}
New-Item -ItemType Directory -Force -Path $ReleaseDist | Out-Null
Copy-Item -Recurse -Force "apps\desktop\dist\*" $ReleaseDist

Write-Host ">>> [5/5] Packaging Windows portable bundle..."
& "$RootDir\scripts\build-windows.ps1"

$SrcHash = (Get-FileHash "apps\desktop\dist\index.html").Hash
$PkgHash = (Get-FileHash "dist\windows\whoosh-desktop\dist\index.html").Hash
if ($SrcHash -ne $PkgHash) {
    throw "Packaged dist\index.html hash mismatch with apps\desktop\dist\index.html"
}

Write-Host ">>> ALL BUILDS SUCCEEDED (frontend + Rust workspace + Windows bundle)"
