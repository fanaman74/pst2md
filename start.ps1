$exe = Join-Path $PSScriptRoot "pst2md.exe"
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    if (Test-Path -LiteralPath (Join-Path $PSScriptRoot "build.ps1") -PathType Leaf) {
        Write-Error "pst2md.exe is missing. Run .\build.ps1 from the source folder first."
    } else {
        Write-Error "pst2md.exe is missing. Extract the full portable ZIP to a writable folder and run start.ps1 from that folder."
    }
    exit 1
}

Push-Location -LiteralPath $PSScriptRoot
try {
    & $exe @args
    exit $LASTEXITCODE
} finally {
    Pop-Location
}
