@echo off
setlocal
rem Запуск Trader и локального LLM-сервиса из каталога проекта.
cd /d "%~dp0"
if not exist logs mkdir logs
cscript //nologo "%~dp0run-llm-hidden.vbs"
powershell -NoProfile -Command "for($i=0;$i -lt 36;$i++){ try { $r=Invoke-WebRequest -Uri 'http://127.0.0.1:8081/health' -TimeoutSec 3 -UseBasicParsing; if($r.StatusCode -eq 200){break} } catch {}; Start-Sleep 5 }"
cscript //nologo "%~dp0run-traderd-hidden.vbs"
endlocal
