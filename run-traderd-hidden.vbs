' Запуск traderd без окна из каталога проекта.
Option Explicit
Dim sh, fso, root, command
Set sh = CreateObject("Wscript.Shell")
Set fso = CreateObject("Scripting.FileSystemObject")
root = fso.GetParentFolderName(WScript.ScriptFullName)
If Not fso.FolderExists(fso.BuildPath(root, "logs")) Then fso.CreateFolder(fso.BuildPath(root, "logs"))
sh.CurrentDirectory = root
command = "cmd /c """ & root & "\target\release\traderd.exe"" run --config """ & root & "\config\trader.toml"" >> """ & root & "\logs\traderd.log"" 2>&1"
sh.Run command, 0, False
