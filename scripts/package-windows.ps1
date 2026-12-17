param(
    [string]$Python = "python",
    [string]$Output = "dist"
)
$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true
$repo = Split-Path -Parent $PSScriptRoot
Push-Location $repo
$oldWorker = $env:VIDOCQ_WORKER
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
        --collect-data sherlock_project --copy-metadata sherlock-project @tomliImports --distpath "$build/dist" `
        --workpath "$build/work" --specpath "$build" workers/sherlock/worker.py
    $env:VIDOCQ_WORKER = "$build/dist/sherlock-worker.exe"
    cargo build --release --locked -p vidocq-app
    $exe = (Resolve-Path 'target/release/Vidocq.exe').Path
    $report = "$build/smoke.json"
    $test = Start-Process $exe -ArgumentList "--smoke-test `"$report`"" -WindowStyle Hidden -PassThru -Wait
    if ($test.ExitCode -ne 0) {
        throw "Smoke test failed. See $report"
    }
    $out = (New-Item -ItemType Directory -Force $Output).FullName
    Copy-Item $exe "$out/Vidocq.exe"
    $digest = (Get-FileHash "$out/Vidocq.exe" -Algorithm SHA256).Hash.ToLowerInvariant()
    "$digest  Vidocq.exe" | Set-Content -Encoding ascii "$out/Vidocq.exe.sha256"
} finally {
    $env:VIDOCQ_WORKER = $oldWorker
    Pop-Location
}
