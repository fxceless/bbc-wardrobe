@echo off
rem Example launcher: enable model swap (preset-a) only.
rem Set LAUNCHER_EXE and TITLE_EXE to your own local paths before running.
set "LAUNCHER_EXE=path\to\launcher.exe"
set "TITLE_EXE=path\to\title.exe"

set BBC_MOD_SWAP=preset-a
"%LAUNCHER_EXE%" run "%TITLE_EXE%" --execute
pause
