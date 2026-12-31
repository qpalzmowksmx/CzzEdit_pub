@echo off
setlocal DisableDelayedExpansion
rem No arguments: open the UI. Pass --rust or --v05 to run the Rust server.
set "CZZ_EXIT=1"
pushd "%~dp0"
if errorlevel 1 goto end
if /I "%~1"=="--rust" goto run_rust
if /I "%~1"=="--v05" goto run_rust
goto run_python

:run_rust
set "CZZ_RUST_BIN=%CD%\versions\v0.5-rust\target\release\czzedit-server.exe"
if not exist "%CZZ_RUST_BIN%" (
  echo Build the Rust server first: cargo build --manifest-path versions\v0.5-rust\Cargo.toml --release --bin czzedit-server
  goto finish
)
shift
set "CZZ_ARGS="
:collect_rust_args
if "%~1"=="" goto exec_rust
set "CZZ_ARGS=%CZZ_ARGS% %1"
shift
goto collect_rust_args
:exec_rust
"%CZZ_RUST_BIN%" --workspace "%CD%\.czzedit" --web-dir "%CD%\shared\web"%CZZ_ARGS%
set "CZZ_EXIT=%ERRORLEVEL%"
goto finish

:run_python
".venv\Scripts\python.exe" -E -s -c "import sys; from pathlib import Path; assert sys.version_info >= (3,10); assert sys.prefix != sys.base_prefix; assert Path(sys.prefix).resolve() == Path('.venv').resolve(); assert 'include-system-site-packages = false' in Path('.venv/pyvenv.cfg').read_text().lower()" >nul 2>&1
if errorlevel 1 (
  echo Run install.cmd first to prepare Python for this project.
  goto finish
)
".venv\Scripts\python.exe" -E -s -m czzedit %*
set "CZZ_EXIT=%ERRORLEVEL%"
:finish
popd
:end
if "%~1"=="" pause
exit /b %CZZ_EXIT%
