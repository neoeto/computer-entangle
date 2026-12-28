$ErrorActionPreference = "Stop"

$RootDir = Split-Path -Parent (Split-Path -Parent $MyInvocation.MyCommand.Path)
Set-Location $RootDir

if ($env:VERSION -and $env:VERSION.Trim().Length -gt 0) {
    $Version = $env:VERSION.Trim() -replace '^v', ''
} else {
    $CargoToml = Get-Content -Path "Cargo.toml" -Raw
    if ($CargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        $Version = "0.1.0"
    }
}

$Arch = if ([Environment]::Is64BitOperatingSystem) { "x86_64" } else { "x86" }
$DistDir = Join-Path $RootDir "dist"
$StageDir = Join-Path $DistDir "Computer-Entangle-$Version-windows-$Arch"
$ZipPath = Join-Path $DistDir "Computer-Entangle-$Version-windows-$Arch.zip"

Write-Host "==> Building Computer Entangle v$Version (windows-$Arch) in release mode..."
cargo build -p entangle-app -p entangle-core --release
if ($LASTEXITCODE -ne 0) { throw "Computer Entangle build failed." }

Write-Host "==> Staging portable release package..."
if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
if (Test-Path $ZipPath) { Remove-Item -Force $ZipPath }
New-Item -ItemType Directory -Force -Path $StageDir | Out-Null

Copy-Item "target\release\entangle-app.exe" (Join-Path $StageDir "ComputerEntangle.exe")
Copy-Item "target\release\entangle-service.exe" $StageDir
Copy-Item "scripts\system-service-windows.ps1" $StageDir
Copy-Item "README.md" (Join-Path $StageDir "README.md")

Write-Host "==> Creating ZIP archive: $ZipPath"
Compress-Archive -Path "$StageDir\*" -DestinationPath $ZipPath -Force

Write-Host "==> Done!"
Get-Item $ZipPath | Format-Table Name, Length
