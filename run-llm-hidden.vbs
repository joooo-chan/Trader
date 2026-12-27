' Запуск llama-server без окна из каталога проекта.
Option Explicit
Dim sh, fso, root, command
Set sh = CreateObject("Wscript.Shell")
Set fso = CreateObject("Scripting.FileSystemObject")
root = fso.GetParentFolderName(WScript.ScriptFullName)
If Not fso.FolderExists(fso.BuildPath(root, "logs")) Then fso.CreateFolder(fso.BuildPath(root, "logs"))
sh.CurrentDirectory = root
command = "cmd /c """ & root & "\runtime\llama\llama-server.exe"" --model """ & root & "\models\qwen3.5-9b-q8_0.gguf"" --port 8081 --host 127.0.0.1 --n-gpu-layers 99 --ctx-size 8192 --batch-size 512 --ubatch-size 256 --threads 6 --flash-attn on --no-webui >> """ & root & "\logs\llm.log"" 2>&1"
sh.Run command, 0, False
