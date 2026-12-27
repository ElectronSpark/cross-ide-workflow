$ErrorActionPreference = 'Stop'
$root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..')).Path
$base = Join-Path $env:USERPROFILE 'AppData\Local\Workflow35\validation'
$target = Join-Path $base ([guid]::NewGuid().ToString('N'))

Push-Location -LiteralPath $root
try {
    $target = (New-Item -ItemType Directory -Path $target).FullName

    $commit = 'unavailable'
    try {
        $head = & git.exe rev-parse --verify HEAD 2>$null
        if ($LASTEXITCODE -eq 0 -and $head) { $commit = $head }
    } catch {
        $commit = 'unavailable'
    }

    Write-Host "Source root: $root"
    Write-Host "Target directory: $target"
    Write-Host "Git commit: $commit"

    & cargo.exe fmt --all --check
    if ($LASTEXITCODE -ne 0) { throw "cargo fmt failed ($LASTEXITCODE)" }

    & cargo.exe test --workspace --offline --locked --release --target-dir $target
    if ($LASTEXITCODE -ne 0) { throw "cargo test failed ($LASTEXITCODE)" }

    & cargo.exe clippy --workspace --all-targets --offline --locked --release --target-dir $target -- -D warnings
    if ($LASTEXITCODE -ne 0) { throw "cargo clippy failed ($LASTEXITCODE)" }
} finally {
    Pop-Location
}
