"""Smoke-test the Windows distributable in an isolated working directory."""
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time

def main():
    source = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory() as scratch:
        folder = Path(scratch)
        executable = Path(shutil.copy2(source, folder / "Vidocq.exe"))
        report = folder / "smoke.json"
        env = os.environ.copy()
        root = Path(os.environ["SystemRoot"])
        env["PATH"] = os.pathsep.join(map(str, [root / "System32", root]))
        env["LOCALAPPDATA"] = scratch
        for key in ("PYTHONHOME", "PYTHONPATH", "VIRTUAL_ENV"):
            env.pop(key, None)
        result = subprocess.run([executable, "--smoke-test", report], cwd=folder, env=env, timeout=120)
        if result.returncode:
            raise RuntimeError(report.read_text() if report.is_file() else f"Smoke test exit {result.returncode}")
        report_data = json.loads(report.read_text())
        assert report_data["status"] == "passed", report_data
        user32 = ctypes.WinDLL("user32")
        callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
        user32.EnumWindows.argtypes = [callback_type, wintypes.LPARAM]
        user32.GetWindowTextW.argtypes = [wintypes.HWND, wintypes.LPWSTR, ctypes.c_int]
        user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
        user32.PostMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
        child = subprocess.Popen([executable], cwd=folder, env=env)
        try:
            def find_child_window():
                found = []

                @callback_type
                def inspect(window, _):
                    owner = wintypes.DWORD()
                    user32.GetWindowThreadProcessId(window, ctypes.byref(owner))
                    if owner.value == child.pid:
                        title = ctypes.create_unicode_buffer(256)
                        user32.GetWindowTextW(window, title, len(title))
                        if title.value == "Vidocq":
                            found.append(window)
                            return False
                    return True

                user32.EnumWindows(inspect, 0)
                return found[0] if found else None

            for _ in range(100):
                window = find_child_window()
                if window:
                    break
                if child.poll() is not None:
                    raise RuntimeError(f"Desktop exited during launch: {child.returncode}")
                time.sleep(0.1)
            else:
                raise RuntimeError("Vidocq window did not open.")
            database = folder / "Vidocq" / "history.sqlite"
            for _ in range(100):
                if database.is_file():
                    break
                if child.poll() is not None:
                    raise RuntimeError(f"Desktop exited before creating SQLite history: {child.returncode}")
                time.sleep(0.1)
            else:
                raise RuntimeError("Desktop did not initialize SQLite history.")
            user32.PostMessageW(window, 0x0010, 0, 0)
            assert child.wait(timeout=15) == 0
            report_data["checks"].append("desktop launch and close with isolated app data")
        finally:
            if child.poll() is None:
                child.kill()
                child.wait()
        print(json.dumps(report_data, indent=2))

if __name__ == "__main__":
    main()
