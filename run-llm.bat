@echo off
rem run-llm.bat — локальный сентимент-сервис (ADR-002, ограничения железа)
rem VRAM: модель 9.8 ГБ + контекст 8K ~= 12 ГБ из 16 (запас >1 ГБ — по требованию владельца)
rem Короткие запросы (150 токенов) — GPU грузится секундными всплесками, не фоном.
cd /d %~dp0
runtime\llama\llama-server.exe ^
  --model models\qwen3.5-9b-q8_0.gguf ^
  --port 8081 ^
  --host 127.0.0.1 ^
  --n-gpu-layers 99 ^
  --ctx-size 8192 ^
  --batch-size 512 --ubatch-size 256 ^
  --threads 6 ^
  --flash-attn on ^
  --no-webui
