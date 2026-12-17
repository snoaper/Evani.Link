@echo off
rem Evani.Link: measure the screen link by double-click. No typing.
rem
rem Runs screen-measure.mjs (the file beside this one) for 10 minutes against the installed
rem Evani.Link (0.4.0 or later) and opens a plain result page: pictures a second, delay, dropped
rem pictures, and pass or fail against the target. When another PC is sharing its screen, the real
rem link between the two PCs is measured; when none is, this PC alone (the installed program's own
rem test copies and a test picture; the real screen is never captured). It changes no setting.
rem Handed over as "Measure the screen link.cmd" next to the installer, with screen-measure.mjs.
setlocal
title Evani.Link: measuring the screen link (10 minutes)
cd /d "%~dp0"
where node >nul 2>nul
if errorlevel 1 (
  echo This needs Node.js, and it was not found on this PC.
  echo Nothing was measured. Ask Evani.App to run the measurement instead.
  echo.
  pause
  exit /b 1
)
if not exist "%~dp0screen-measure.mjs" (
  echo The file screen-measure.mjs should be in the same folder as this one, and it is missing.
  echo Nothing was measured.
  echo.
  pause
  exit /b 1
)
echo Measuring the Evani.Link screen link for 10 minutes.
echo Leave this window open: it shows a line a minute and closes by itself.
echo The result then opens in your browser.
echo.
node "%~dp0screen-measure.mjs" --auto --minutes 10 --open
exit /b %errorlevel%
