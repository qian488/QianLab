[CmdletBinding()]
param(
    [ValidateSet("Check", "Build", "Run", "Smoke", "Clean")]
    [string]$Action = "Check",
    [switch]$Release,
    [ValidateRange(1, 20)]
    [int]$Count = 5
)

$ErrorActionPreference = "Stop"
$python = Get-Command python -ErrorAction SilentlyContinue
if (-not $python) {
    [Console]::Error.WriteLine("Install Python 3.10 or newer and add it to PATH.")
    exit 2
}

$arguments = @((Join-Path $PSScriptRoot "build.py"), $Action.ToLowerInvariant())
if ($Release) {
    $arguments += "--release"
}
if ($Action -eq "Smoke") {
    $arguments += @("--count", $Count)
}
& $python @arguments
exit $LASTEXITCODE
