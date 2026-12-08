@echo off
setlocal EnableExtensions
rem The repository may live on a \\wsl.localhost\... share. cmd.exe cannot use a
rem UNC path as the current directory ("UNC paths are not supported"), so
rem "cd /d" silently leaves cmd in C:\Windows and cargo is then not found.
rem pushd maps a temporary drive instead.
pushd "%~dp0" >nul 2>nul
if errorlevel 1 (
  echo [ERROR] Could not enter the repository directory "%~dp0".
  pause
  exit /b 1
)

set "SIM_DIR=%LOCALAPPDATA%\OnuronOS\nilsim"
set "PREBUILT=%SIM_DIR%\nilsim.exe"

rem 1) A Windows Rust toolchain is freshest. The cargo inside WSL cannot build
rem    or launch this Windows GUI binary, so only a Windows cargo counts.
where cargo >nul 2>nul
if not errorlevel 1 (
  echo [*] Building and starting the simulator with Windows cargo...
  cargo run --release -p nilsim -- %*
  set "RC=%ERRORLEVEL%"
  popd
  exit /b %RC%
)

rem 2) No Windows cargo. Prefer a binary built by this checkout, else the CI
rem    artifact. Both live outside the WSL share so Windows can execute them.
if not exist "%PREBUILT%" (
  if exist "target\release\nilsim.exe" (
    echo [*] Installing the local Windows release build as the simulator...
    if not exist "%SIM_DIR%" mkdir "%SIM_DIR%"
    copy /y "target\release\nilsim.exe" "%PREBUILT%" >nul
  )
)

if exist "%PREBUILT%" (
  if not exist "%SIM_DIR%\storage" (
    if exist "storage" (
      echo [*] Seeding the simulator storage from the repository...
      xcopy "storage" "%SIM_DIR%\storage" /E /I /Q >nul
    )
  )
  echo [*] Starting the prebuilt simulator ^(no Windows cargo found^)...
  start "" /d "%SIM_DIR%" "%PREBUILT%" %* >nul 2>nul
  popd
  exit /b 0
)

echo [ERROR] No Windows Rust toolchain and no prebuilt nilsim.exe.
echo.
echo The cargo in WSL cannot help: nilsim is a Windows GUI binary.
echo.
echo Fix it in one of two ways:
echo   1. Download the CI artifact "nilsim-windows-x64" ^(nilsim.exe^) and copy it to:
echo        %PREBUILT%
echo   2. Install Rust for Windows from https://rustup.rs and run this file again.
echo.
echo The simulator also needs the Microsoft Edge WebView2 runtime.
pause
popd
exit /b 1
