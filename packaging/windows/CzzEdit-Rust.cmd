@echo off
setlocal EnableExtensions DisableDelayedExpansion
chcp 65001 >nul

set "CZZ_DIR=%~dp0"
if "%CZZ_DIR:~-1%"=="\" set "CZZ_DIR=%CZZ_DIR:~0,-1%"
set "CZZ_WS=%LOCALAPPDATA%\CzzEdit\workspace"
set "CZZ_WEB=%CZZ_DIR%\web"
set "CZZ_EXE=%CZZ_DIR%\czzedit-server.exe"
set "CZZ_PORT=8765"

if not exist "%CZZ_EXE%" (
  echo czzedit-server.exe not found next to this script.
  pause
  exit /b 1
)

rem Detect optional --port <number> so the UI opens on the matching port.
set "CZZ_EXPECT_PORT="
for %%A in (%*) do (
  if defined CZZ_EXPECT_PORT (
    set "CZZ_PORT=%%~A"
    set "CZZ_EXPECT_PORT="
  ) else if /I "%%~A"=="--port" (
    set "CZZ_EXPECT_PORT=1"
  )
)

rem Poll /api/health in the background, then open Edge/Chrome app window (or default browser).
start "" /b powershell -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -Command ^
  "$url = 'http://127.0.0.1:%CZZ_PORT%';" ^
  "$health = $url + '/api/health';" ^
  "$ready = $false;" ^
  "for ($i = 0; $i -lt 30; $i++) {" ^
  "  try { $r = Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 $health; if ($r.StatusCode -eq 200) { $ready = $true; break } } catch {}" ^
  "  Start-Sleep -Milliseconds 500" ^
  "}" ^
  "if ($ready) {" ^
  "  $edge = (Get-Command msedge.exe -ErrorAction SilentlyContinue).Source;" ^
  "  if (-not $edge) { foreach ($p in @(\"$env:ProgramFiles(x86)\Microsoft\Edge\Application\msedge.exe\", \"$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe\")) { if (Test-Path $p) { $edge = $p; break } } }" ^
  "  $chrome = (Get-Command chrome.exe -ErrorAction SilentlyContinue).Source;" ^
  "  if (-not $chrome) { foreach ($p in @(\"$env:ProgramFiles\Google\Chrome\Application\chrome.exe\", \"$env:ProgramFiles(x86)\Google\Chrome\Application\chrome.exe\", \"$env:LOCALAPPDATA\Google\Chrome\Application\chrome.exe\")) { if (Test-Path $p) { $chrome = $p; break } } }" ^
  "  if ($edge) { Start-Process -FilePath $edge -ArgumentList \"--app=$url\" }" ^
  "  elseif ($chrome) { Start-Process -FilePath $chrome -ArgumentList \"--app=$url\" }" ^
  "  else { Start-Process $url }" ^
  "}"

echo CzzEdit Rust server starting on http://127.0.0.1:%CZZ_PORT%
echo Workspace: %CZZ_WS%
echo Press Ctrl+C or close this window to stop.
"%CZZ_EXE%" --workspace "%CZZ_WS%" --web-dir "%CZZ_WEB%" %*
set "CZZ_EXIT=%ERRORLEVEL%"
if not "%CZZ_EXIT%"=="0" pause
exit /b %CZZ_EXIT%
