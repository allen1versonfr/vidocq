param(
    [string]$Python = "python",
    [string]$Output = "dist"
)
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
$repo = Split-Path -Parent $PSScriptRoot
Push-Location $repo
$oldWorker = $env:VIDOCQ_WORKER
$oldDecoders = $env:VIDOCQ_DECODERS
try {
    $build = (New-Item -ItemType Directory -Force 'target/windows-package').FullName
    & $Python -m venv "$build/venv"
    $pythonCommand = "$build/venv/Scripts/python.exe"
    & $pythonCommand -m pip install -r workers/sherlock/requirements.txt
    # Compiled tomli wheels can import a generated top-level mypyc module.
    $tomliExtensionModules = & $pythonCommand -c "from importlib.metadata import files; print(' '.join(p.name.split('.')[0] for p in files('tomli') if '__mypyc.' in p.name))"
    $tomliImports = @()
    foreach ($module in ($tomliExtensionModules -split ' ' | Where-Object { $_ })) {
        $tomliImports += @('--hidden-import', $module)
    }
    & $pythonCommand -m PyInstaller --noconfirm --onefile --name sherlock-worker `
        --collect-data sherlock_project --add-data "$repo/workers/sherlock/removed.json;." --copy-metadata sherlock-project @tomliImports --distpath "$build/dist" `
        --workpath "$build/work" --specpath "$build" workers/sherlock/worker.py
    $env:VIDOCQ_WORKER = "$build/dist/sherlock-worker.exe"
    Remove-Item -Recurse -Force "$build/decoder-packages" -ErrorAction SilentlyContinue
    & $pythonCommand -m pip download --require-hashes --no-deps --only-binary :all: --platform win_amd64 `
        --python-version 3.12 --implementation cp --abi cp312 --abi abi3 --dest "$build/decoder-packages" -r workers/decoders/requirements.txt
    & $pythonCommand workers/decoders/collect.py "$build/decoder-packages" "$build/decoders"
    if ($LASTEXITCODE -ne 0) { throw "The CleanSweep decoders are incomplete" }
    $env:VIDOCQ_DECODERS = "$build/decoders"
    cargo build --release --locked -p vidocq-app
    $exe = (Resolve-Path 'target/release/Vidocq.exe').Path
    $report = "$build/smoke.json"
    $test = Start-Process $exe -ArgumentList "--smoke-test `"$report`"" -WindowStyle Hidden -PassThru -Wait
    if ($test.ExitCode -ne 0) {
        throw "Smoke test failed. See $report"
    }
    $fixtures = @('directory', 'account-evidence', 'phone', 'address', 'association')
    foreach ($fixture in $fixtures) {
        $fixtureReport = Join-Path $build "$fixture-$([Guid]::NewGuid()).json"
        $test = Start-Process $exe -ArgumentList "benchmark-$fixture-fixture `"$fixtureReport`"" -WindowStyle Hidden -PassThru -Wait
        if ($test.ExitCode -ne 0) { throw "Packaged fixture $fixture failed" }
        $result = Get-Content -Raw $fixtureReport | ConvertFrom-Json
        if ($result.scores.precision -ne 1 -or $result.scores.overall_recall -ne 1) { throw "Packaged fixture $fixture regressed" }
        if ($null -ne $result.correct_cases -and $result.correct_cases -ne $result.cases) { throw "Packaged fixture $fixture has incorrect cases" }
        if ($fixture -eq 'association' -and (!$result.artifact_digest_matched -or !$result.artifact_change_detected)) { throw 'Packaged artifact integrity fixture regressed' }
    }
    $out = (New-Item -ItemType Directory -Force $Output).FullName
    Copy-Item $exe "$out/Vidocq.exe"
    $digest = (Get-FileHash "$out/Vidocq.exe" -Algorithm SHA256).Hash.ToLowerInvariant()
    "$digest  Vidocq.exe" | Set-Content -Encoding ascii "$out/Vidocq.exe.sha256"
} finally {
    $env:VIDOCQ_WORKER = $oldWorker
    $env:VIDOCQ_DECODERS = $oldDecoders
    Pop-Location
}
