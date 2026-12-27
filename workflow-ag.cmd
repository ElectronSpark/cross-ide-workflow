@echo off
setlocal DisableDelayedExpansion
set "base=%USERPROFILE%\AppData\Local\Workflow35"
set "bridge=%base%\releases\4.0.1-ag\workflow-antigravity.exe"
if not exist "%bridge%" goto missing
if /i "%~1"=="call" goto call
if /i not "%~1"=="connect" exit /b 2
"%bridge%" --runtime "%base%\live" connect
exit /b %errorlevel%
:call
"%bridge%" --runtime "%base%\live" call
exit /b %errorlevel%
:missing
echo {"error":"No local Workflow35 Antigravity bridge for this Windows user"}
exit /b 1
