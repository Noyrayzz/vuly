param(
    [switch]$SkipBuild
)

$ErrorActionPreference = "Stop"

$RepoRoot = Resolve-Path (Join-Path $PSScriptRoot "..\..")
Push-Location $RepoRoot
try {
    $cargoToml = Get-Content (Join-Path $RepoRoot "Cargo.toml") -Raw
    if ($cargoToml -match '(?m)^version\s*=\s*"([^"]+)"') {
        $Version = $Matches[1]
    } else {
        throw "Could not read version from Cargo.toml"
    }

    if (-not $SkipBuild) {
        Write-Host "Building Vuly v$Version (release)..."
        cargo build --release
        if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
    }

    $distDir = Join-Path $RepoRoot "dist"
    New-Item -ItemType Directory -Force -Path $distDir | Out-Null

    $releaseExe = Join-Path $RepoRoot "target\release\vuly.exe"
    $mpvDll = Join-Path $RepoRoot ".deps\mpv\libmpv-2.dll"
    $sourceDir = $distDir

    if (Test-Path $releaseExe) {
        try {
            Copy-Item $releaseExe (Join-Path $distDir "vuly.exe") -Force -ErrorAction Stop
        } catch {
            # If dist\vuly.exe is currently running, stage into target\installer-stage instead.
            $sourceDir = Join-Path $RepoRoot "target\installer-stage"
            New-Item -ItemType Directory -Force -Path $sourceDir | Out-Null
            Copy-Item $releaseExe (Join-Path $sourceDir "vuly.exe") -Force
        }
    } elseif (-not (Test-Path (Join-Path $distDir "vuly.exe"))) {
        throw "Missing vuly.exe in target\release or dist"
    }

    if (Test-Path $mpvDll) {
        if ($sourceDir -eq $distDir) {
            try { Copy-Item $mpvDll (Join-Path $distDir "libmpv-2.dll") -Force -ErrorAction Stop } catch {}
        } else {
            Copy-Item $mpvDll (Join-Path $sourceDir "libmpv-2.dll") -Force
        }
    } elseif (Test-Path (Join-Path $distDir "libmpv-2.dll")) {
        if ($sourceDir -ne $distDir) {
            Copy-Item (Join-Path $distDir "libmpv-2.dll") (Join-Path $sourceDir "libmpv-2.dll") -Force
        }
    } else {
        throw "Missing libmpv-2.dll in .deps\mpv or dist"
    }

    $isccCandidates = @(
        (Get-Command "iscc.exe" -ErrorAction SilentlyContinue | Select-Object -ExpandProperty Source -ErrorAction SilentlyContinue),
        (Join-Path $env:LOCALAPPDATA "Programs\Inno Setup 6\ISCC.exe"),
        "C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
        "C:\Program Files\Inno Setup 6\ISCC.exe"
    ) | Where-Object { $_ -and (Test-Path $_) }

    $iscc = $isccCandidates | Select-Object -First 1
    if (-not $iscc) {
        throw "Inno Setup 6 (ISCC.exe) not found. Install it with: winget install JRSoftware.InnoSetup"
    }

    Write-Host "Compiling Windows installer with $iscc..."
    & $iscc "/DAppVersion=$Version" "/DSourceDir=$sourceDir" (Join-Path $PSScriptRoot "vuly.iss")
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }

    $outFile = Join-Path $distDir "vuly-$Version-x64-setup.exe"
    if (-not (Test-Path $outFile)) {
        throw "Expected installer was not produced at $outFile"
    }

    $sizeMb = [math]::Round((Get-Item $outFile).Length / 1MB, 2)
    Write-Host "Built installer: $outFile ($sizeMb MB)"
} finally {
    Pop-Location
}
