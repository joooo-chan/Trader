@echo off
rem run.bat — запуск trader (этап 0: сборщик + дашборд)
rem Дашборд: http://localhost:8080
cd /d %~dp0
if not exist config\trader.toml copy config\trader.example.toml config\trader.toml >nul
"%USERPROFILE%\.cargo\bin\cargo.exe" run --release -p traderd -- run --config config\trader.toml
