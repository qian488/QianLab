[CmdletBinding()]
param(
    [ValidateSet("Check", "Build", "Run", "Smoke", "Clean")]
    [string]$Action = "Check",
    [switch]$Release,
    [ValidateRange(1, 20)]
    [int]$Count = 5
)

$ErrorActionPreference = "Stop"
$OsDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$Manifest = Join-Path $OsDir "Cargo.toml"
$Target = "x86_64-unknown-none"
$Profile = if ($Release) { "release" } else { "debug" }
$TargetDir = Join-Path $OsDir "target"
$ImagePath = Join-Path $TargetDir "os.img"

function Find-CommandOrNull([string]$Name) {
    return Get-Command $Name -ErrorAction SilentlyContinue
}

function Get-MissingToolMessage([string]$Name) {
    switch ($Name) {
        "cargo" { return "Install Rust with rustup: https://rustup.rs/" }
        "rustc" { return "Install the Rust compiler with rustup: https://rustup.rs/" }
        "rustup" { return "Install Rust with rustup: https://rustup.rs/" }
        "qemu-system-x86_64" { return "Install QEMU and add its bin directory to PATH: https://www.qemu.org/download/" }
        "cargo-bootimage" { return "Install the image builder with: cargo install bootimage" }
        default { return "Install '$Name' and add it to PATH." }
    }
}

function Test-Toolchain([switch]$RequireQemu) {
    $missing = [System.Collections.Generic.List[string]]::new()
    foreach ($name in @("cargo", "rustc", "rustup", "cargo-bootimage")) {
        if (-not (Find-CommandOrNull $name)) {
            $missing.Add("  - $name. $((Get-MissingToolMessage $name))")
        }
    }

    if ($RequireQemu -and -not (Find-CommandOrNull "qemu-system-x86_64")) {
        $missing.Add("  - qemu-system-x86_64. $((Get-MissingToolMessage "qemu-system-x86_64"))")
    }

    if ($missing.Count -gt 0) {
        Write-Host ("QEMU lab toolchain is incomplete:`n" + ($missing -join "`n"))
        return $false
    }

    $installedTargets = & rustup target list --installed 2>$null
    if ($LASTEXITCODE -ne 0 -or $installedTargets -notcontains $Target) {
        Write-Host "Rust target '$Target' is missing. Add it with: rustup target add $Target"
        return $false
    }

    Write-Host "Toolchain ready: cargo, rustup, cargo-bootimage, and target '$Target'."
    if ($RequireQemu) {
        Write-Host "QEMU ready: qemu-system-x86_64."
    }
    return $true
}

function Invoke-Cargo([string[]]$Arguments) {
    & cargo @Arguments
    if ($LASTEXITCODE -ne 0) {
        throw "cargo command failed with exit code $LASTEXITCODE."
    }
}

function Build-Image {
    if (-not (Test-Toolchain)) {
        throw "Install the missing tools and retry."
    }

    Write-Host "Building qian-kernel-lab for $Target ($Profile)..."
    $cargoArguments = @(
        "bootimage",
        "--manifest-path", $Manifest,
        "--target", $Target,
        "--bin", "qian-kernel-lab",
        "--verbose"
    )
    if ($Release) {
        $cargoArguments += "--release"
    }
    Invoke-Cargo $cargoArguments

    $profileDir = Join-Path $TargetDir (Join-Path $Target $Profile)
    $builtImage = Get-ChildItem -Path $TargetDir -Filter "bootimage-qian-kernel-lab.bin" -File -Recurse | Select-Object -First 1
    if ($null -eq $builtImage) {
        throw "cargo bootimage completed but no boot image was found under '$profileDir'."
    }

    New-Item -ItemType Directory -Force -Path $TargetDir | Out-Null
    Copy-Item -LiteralPath $builtImage.FullName -Destination $ImagePath -Force
    Write-Host "Boot image: $ImagePath"
    return $ImagePath
}

function Invoke-Qemu([string]$Image, [string]$SerialPath, [int]$TimeoutMs = 5000) {
    $arguments = @(
        "-drive", "format=raw,file=$Image",
        "-serial", "file:$SerialPath",
        "-monitor", "none",
        "-display", "none",
        "-no-reboot",
        "-no-shutdown"
    )
    # Keep this invocation portable across Windows PowerShell and pwsh on CI.
    # QEMU has no graphical display in this mode, so a visible window is not
    # created even when the host does not support WindowStyle.
    $process = Start-Process -FilePath "qemu-system-x86_64" -ArgumentList $arguments -PassThru
    try {
        if (-not $process.WaitForExit($TimeoutMs)) {
            $process.Kill()
            $process.WaitForExit()
        }
    }
    finally {
        if (-not $process.HasExited) {
            $process.Kill()
        }
    }
}

switch ($Action) {
    "Check" {
        $ready = Test-Toolchain
        if (-not $ready) { exit 2 }
    }
    "Build" {
        Build-Image | Out-Null
    }
    "Run" {
        if (-not (Test-Toolchain -RequireQemu)) { throw "Install the missing tools and retry." }
        $image = Build-Image
        Write-Host "Starting QEMU. Stop it with Ctrl+C."
        & qemu-system-x86_64 -drive "format=raw,file=$image" -serial stdio -monitor none
    }
    "Smoke" {
        if (-not (Test-Toolchain -RequireQemu)) { throw "Install the missing tools and retry." }
        $image = Build-Image
        $smokeDir = Join-Path $TargetDir "smoke"
        New-Item -ItemType Directory -Force -Path $smokeDir | Out-Null
        for ($run = 1; $run -le $Count; $run++) {
            $serial = Join-Path $smokeDir "run-$run.log"
            Remove-Item -LiteralPath $serial -Force -ErrorAction SilentlyContinue
            Write-Host "QEMU cold start $run/$Count..."
            Invoke-Qemu -Image $image -SerialPath $serial
            $output = if (Test-Path $serial) { Get-Content -Raw -LiteralPath $serial } else { "" }
            if ($output -notmatch "Hello OS" -or $output -notmatch "qian-kernel-lab: booted") {
                throw "QEMU cold start $run did not print the expected boot lines. Serial log: $serial"
            }
        }
        Write-Host "QEMU smoke test passed: $Count cold starts printed Hello OS."
    }
    "Clean" {
        if (Test-Path $TargetDir) {
            Remove-Item -LiteralPath $TargetDir -Recurse -Force
            Write-Host "Removed $TargetDir"
        }
    }
}
