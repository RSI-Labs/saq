param(
    [string]$Saq = "target\release\saq.exe",
    [string]$OutDir = "artifacts\windows",
    [string]$Workspace = (Get-Location).Path
)

$ErrorActionPreference = "Stop"
$Workspace = (Resolve-Path $Workspace).Path
$Saq = (Resolve-Path (Join-Path $Workspace $Saq)).Path
New-Item -ItemType Directory -Force (Join-Path $Workspace $OutDir) | Out-Null
$OutDir = (Resolve-Path (Join-Path $Workspace $OutDir)).Path
$env:SAQ_CACHE_DIR = Join-Path $OutDir "cache"
Push-Location $Workspace
try {
    $evidence = [ordered]@{
        platform = [System.Runtime.InteropServices.RuntimeInformation]::OSDescription
        powershell = $PSVersionTable.PSVersion.ToString()
        saq = $Saq
        started_at = (Get-Date).ToUniversalTime().ToString("o")
        steps = @()
    }

    foreach ($tool in @("clang", "clang-cl", "rustc", "cargo")) {
        $path = (Get-Command $tool -ErrorAction SilentlyContinue).Source
        $version = if ($path) { (& $tool --version 2>&1 | Select-Object -First 1) } else { "missing" }
        $evidence[$tool] = @{ path = $path; version = "$version" }
    }

    function Invoke-SaqLog {
        param([string]$Name, [string[]]$Arguments)
        $log = Join-Path $OutDir "$Name.log"
        Write-Host "== $Name =="
        & $Saq @Arguments 2>&1 | Tee-Object -FilePath $log
        $status = $LASTEXITCODE
        $evidence.steps += [ordered]@{ name = $Name; exit = $status; log = $log }
        if ($status -ne 0) {
            throw "$Name failed with exit code $status; see $log"
        }
    }

    Invoke-SaqLog "saq-test-all" @("test", ".")
    $smoke = @("ffi", "async_chain", "gc_tracing", "gc_parallel", "drop_glue", "async_drop")
    foreach ($name in $smoke) {
        Invoke-SaqLog "saq-test-$name" @("test", ".", "--filter", $name)
    }

    $hello = Join-Path $OutDir "hello.exe"
    Invoke-SaqLog "saq-build-hello" @("build", "examples/hello.saq", "-o", $hello)
    $helloOutput = (& $hello 2>&1 | Out-String).Trim()
    $helloStatus = $LASTEXITCODE
    $evidence.steps += [ordered]@{
        name = "run-hello"
        exit = $helloStatus
        output = $helloOutput
    }
    if ($helloStatus -ne 0 -or $helloOutput -ne "hello, saq") {
        throw "Windows hello smoke failed (exit=$helloStatus output=$helloOutput)"
    }

    $evidence.finished_at = (Get-Date).ToUniversalTime().ToString("o")
    $evidence | ConvertTo-Json -Depth 6 | Set-Content (Join-Path $OutDir "evidence.json") -Encoding UTF8
    Write-Host "windows native smoke: all green"
}
finally {
    Pop-Location
}
