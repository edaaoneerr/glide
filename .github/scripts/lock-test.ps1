# Lock-screen helper on a real Windows (CI): install the service, lock the
# session, show what the helper reports, unlock is not possible here.
param([string]$Exe)
$dir = "$env:APPDATA\glide"
Start-Process $Exe
Start-Sleep 8
Get-Process glide -ErrorAction SilentlyContinue | Format-Table Id, SessionId, Path | Out-String
$p = Start-Process $Exe -ArgumentList "--lock-install `"$dir`"" -PassThru -Wait
"install exit code: $($p.ExitCode)"
Get-Service GlideLockScreen -ErrorAction SilentlyContinue | Format-List Name, Status, StartType | Out-String
query session
rundll32.exe user32.dll,LockWorkStation
Start-Sleep 12
"processes after locking:"
Get-Process glide, glide-lock, LogonUI -ErrorAction SilentlyContinue | Format-Table Id, ProcessName, SessionId | Out-String
"--- user log"
Get-Content "$dir\log.txt" -Tail 40
"--- Program Files\Glide"
Get-ChildItem "$env:ProgramFiles\Glide" -Recurse | Format-Table Length, FullName | Out-String
Get-ChildItem "$env:ProgramFiles\Glide" -Recurse -Filter *.txt | ForEach-Object { "--- $($_.FullName)"; Get-Content $_.FullName -Tail 40 }
"quit the signed-in Glide: the helper must take over by itself"
Get-Process glide -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep 8
Get-ChildItem "$env:ProgramFiles\Glide" -Recurse -Filter log.txt | ForEach-Object { Get-Content $_.FullName -Tail 25 }
netstat -ano | Select-String ":24810"
$p = Start-Process $Exe -ArgumentList "--lock-uninstall" -PassThru -Wait
"uninstall exit code: $($p.ExitCode)"
Get-Process glide-lock -ErrorAction SilentlyContinue | Format-Table | Out-String
Test-Path "$env:ProgramFiles\Glide"
