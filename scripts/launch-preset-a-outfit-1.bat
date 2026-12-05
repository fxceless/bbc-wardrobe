@echo off
rem Example launcher: enable model swap (preset-a) + outfit-1 (default outfit, recommended for loaded saves).
rem Set LAUNCHER_EXE and TITLE_EXE to your own local paths before running.
set "LAUNCHER_EXE=path\to\launcher.exe"
set "TITLE_EXE=path\to\title.exe"

set BBC_MOD_SWAP=preset-a
set BBC_MOD_OUTFIT=outfit-1
"%LAUNCHER_EXE%" run "%TITLE_EXE%" --execute
pause
