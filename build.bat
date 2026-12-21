@echo off
setlocal
title RustTM build
cd /d "%~dp0"
rem Link the C runtime statically: RustTM then runs on PCs without the
rem Visual C++ Redistributable (no "VCRUNTIME140.dll was not found").
rem --remap-path-prefix: the exe shows "~" and "." instead of this PC's folders
rem (C:\Users\<name>\...) in its internal error messages.
set "RUSTFLAGS=-C target-feature=+crt-static --remap-path-prefix=%USERPROFILE%=~ --remap-path-prefix=%CD%=."
set "MODERN=1"

echo === Updating Rust (needs 1.95 or newer) ===
rustup update stable
if errorlevel 1 goto fail

echo.
echo === Closing RustTM copies running from this build folder (so the exe can be replaced) ===
powershell -NoProfile -Command "Get-Process rusttm -ErrorAction SilentlyContinue | Where-Object { $_.Path -like '%CD%\target\*' } | Stop-Process -Force"

echo === [1/3] Building RustTM (first build takes a few minutes) ===
cargo build --release
if errorlevel 1 goto fail

echo.
echo === [2/3] Windows 11 right-click menu: DLL + signed package ===
cargo build --release -p rusttm-shellext -p rusttm-pack
if errorlevel 1 goto nomodern
powershell -NoProfile -ExecutionPolicy Bypass -File "packaging\build-package.ps1" -Root "%CD%"
if errorlevel 1 goto nomodern
goto payload

:nomodern
echo.
echo WARNING: The Windows 11 right-click menu package was not built - see the message above.
echo          RustTM-Setup.exe still works; RustTM's menu entry then sits under "Show more options".
set "MODERN=0"

:payload
echo.
echo === [3/3] Packing everything into RustTM-Setup.exe ===
if exist "target\payload" rmdir /s /q "target\payload"
mkdir "target\payload"
copy /y "target\release\rusttm.exe" "target\payload\" >nul || goto fail
if "%MODERN%"=="1" copy /y "target\release\rusttm_shellext.dll" "target\payload\" >nul
if "%MODERN%"=="1" copy /y "target\package\RustTM.ContextMenu.msix" "target\payload\" >nul
if "%MODERN%"=="1" copy /y "target\package\RustTM.cer" "target\payload\" >nul
set "RUSTTM_PAYLOAD_DIR=%CD%\target\payload"
cargo build --release -p rusttm-setup
if errorlevel 1 goto fail
if not exist "dist" mkdir "dist"
copy /y "target\release\rusttm-setup.exe" "dist\RustTM-Setup.exe" >nul || goto fail

echo.
echo === Done ===
echo   Installer for you and your friends:  %CD%\dist\RustTM-Setup.exe
echo   The app on its own:                  %CD%\target\release\rusttm.exe
if "%MODERN%"=="0" echo   Note: built without the Windows 11 menu package - see the warning above.
echo.
echo Send RustTM-Setup.exe to your friends: they double-click it and press Install.
echo Windows SmartScreen may say "Windows protected your PC" - click More info, then Run anyway.
explorer.exe /select,"%CD%\dist\RustTM-Setup.exe"
pause
exit /b 0

:fail
echo.
echo Build failed. See the errors above.
pause
exit /b 1
