# Vidocq

Vidocq is a native Windows desktop tool for checking public profiles by username.

Open Vidocq.exe, enter your usernames, choose platforms by name, and run Sherlock. The Results view supports filtering, platform sorting, copying URLs, and JSON export. Treat matches as unverified identities. History is stored at %LOCALAPPDATA%\Vidocq\history.sqlite.

## Build and test

Use 64-bit Windows with Rust (MSVC), the Visual Studio C++ build tools, PowerShell 7, and Python 3.12. Run the following from the repository root.

    cargo test --workspace --locked
    pwsh -File scripts/package-windows.ps1

The package script builds a standalone executable with the pinned Sherlock worker and writes it and its SHA-256 digest to dist. Run the desktop smoke test from an interactive Windows session.

    python scripts/smoke-windows.py dist/Vidocq.exe

The Benchmarks page is a placeholder while the private dataset runner is implemented.
