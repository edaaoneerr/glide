# Backup of the current working setup (deletes and changes nothing).
# Mevcut çalışan düzenin yedeği (hiçbir şeyi silmez, değiştirmez).
# Usage / Kullanım: powershell -ExecutionPolicy Bypass -File tools\backup-current-setup.ps1
$ts = Get-Date -Format "yyyyMMdd-HHmmss"
$dst = Join-Path $env:USERPROFILE "monkvm-backup-$ts"
New-Item -ItemType Directory -Force -Path $dst | Out-Null
$paths = @(
  "$env:APPDATA\monkvm", "$env:LOCALAPPDATA\Programs\monkvm",
  "$env:APPDATA\Deskflow", "$env:LOCALAPPDATA\Deskflow", "$env:ProgramData\Deskflow",
  "$env:APPDATA\Synergy", "$env:APPDATA\Barrier",
  "C:\ControlMyMonitor",
  "$env:APPDATA\Microsoft\Windows\Start Menu\Programs\Startup"
)
foreach ($p in $paths) {
  if (Test-Path $p) {
    $name = ($p -replace '[:\\ ]', '_')
    Copy-Item -Recurse -Force -Path $p -Destination (Join-Path $dst $name)
    "kopyalandı: $p"
  }
}
# AutoHotkey betikleri: çalışan AHK süreçlerinin komut satırından bul
Get-CimInstance Win32_Process | Where-Object { $_.Name -match 'AutoHotkey' } | ForEach-Object {
  $_.CommandLine | Out-File -Append (Join-Path $dst "ahk-processes.txt")
  if ($_.CommandLine -match '"([^"]+\.ahk)"') { Copy-Item -Force $Matches[1] $dst; "kopyalandı: $($Matches[1])" }
}
reg export "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" (Join-Path $dst "run-hkcu.reg") /y | Out-Null
reg export "HKCU\Software\Deskflow" (Join-Path $dst "deskflow-hkcu.reg") /y 2>$null | Out-Null
Get-Process | Where-Object { $_.Name -match 'deskflow|AutoHotkey|winddc|ControlMyMonitor' } |
  Select-Object Name, Id, Path | Out-File (Join-Path $dst "processes.txt")
"Yedek: $dst"
