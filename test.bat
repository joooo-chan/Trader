@echo off
rem test.bat — тесты под MSVC (vcvars64 + cargo test)
cd /d %~dp0
call "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat" >nul
"%USERPROFILE%\.cargo\bin\cargo.exe" test --release %*
