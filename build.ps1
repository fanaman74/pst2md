param(
    [switch]$SkipFrontend
)

$ErrorActionPreference = "Continue"
if (Get-Variable PSNativeCommandUseErrorActionPreference -ErrorAction SilentlyContinue) {
    $PSNativeCommandUseErrorActionPreference = $false
}
Set-Location -LiteralPath $PSScriptRoot

if (-not $SkipFrontend) {
    $nodeModules = Join-Path $PSScriptRoot "frontend\node_modules"
    if (-not (Test-Path -LiteralPath $nodeModules)) {
        Write-Host "Installing frontend dependencies..." -ForegroundColor Cyan
        Push-Location (Join-Path $PSScriptRoot "frontend")
        try {
            pnpm install --frozen-lockfile
            if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        }
        finally {
            Pop-Location
        }
    }

    Write-Host "Building frontend..." -ForegroundColor Cyan
    Push-Location (Join-Path $PSScriptRoot "frontend")
    try {
        pnpm typecheck
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
        pnpm build
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }
    finally {
        Pop-Location
    }
}

Write-Host "Building release executable..." -ForegroundColor Cyan
& cmd.exe /d /c "cargo build --release --locked 2>&1"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

try {
    Copy-Item -LiteralPath "target\release\pst2md.exe" -Destination "pst2md.exe" -Force -ErrorAction Stop
    $hash = (Get-FileHash -LiteralPath "pst2md.exe" -Algorithm SHA256 -ErrorAction Stop).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "SHA256SUMS.txt" -Value "$hash  pst2md.exe" -Encoding ascii -ErrorAction Stop
}
catch {
    Write-Host ""
    Write-Host "Could not update the executable or checksum: $_" -ForegroundColor Yellow
    exit 1
}

Write-Host ""
Write-Host "Built: $PSScriptRoot\pst2md.exe" -ForegroundColor Green
Write-Host "Run .\start.ps1 or double-click pst2md.exe."
