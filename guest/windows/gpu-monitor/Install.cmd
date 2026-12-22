@echo off
rem SPDX-License-Identifier: LicenseRef-RUXN-Personal-1.1
setlocal
set "csc=%SystemRoot%\Microsoft.NET\Framework64\v4.0.30319\csc.exe"
if not exist "%csc%" set "csc=%SystemRoot%\Microsoft.NET\Framework\v4.0.30319\csc.exe"
if not exist "%csc%" goto fail
for /f "usebackq delims=" %%D in (`powershell -NoProfile -Command "[Environment]::GetFolderPath('Desktop')"`) do set "desktop=%%D"
if not defined desktop goto fail
if exist "%desktop%\Guesthouse GPU.exe" goto exists
"%csc%" /nologo /target:exe /platform:anycpu /out:"%desktop%\Guesthouse GPU.exe" "%~dp0GpuMonitor.cs"
if errorlevel 1 goto fail
start "" "%desktop%\Guesthouse GPU.exe"
exit /b
:exists
echo A GPU monitor already exists on this Desktop. It was kept.
pause
exit /b 1
:fail
echo Could not build the GPU monitor with the system C# compiler.
pause
exit /b 1
