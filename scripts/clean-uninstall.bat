@echo off
title Remove RustTM (fresh install)
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0clean-uninstall.ps1"
echo.
pause
