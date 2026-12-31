# Opens the tray panel several times on a real Windows while state refreshes
# pour in, and checks that Glide survives (0.1.157 exited here).
param([string]$Exe, [switch]$ExpectCrash)
$env:GLIDE_PORTABLE = "1"
Add-Type @"
using System; using System.Runtime.InteropServices;
public static class W {
  [DllImport("user32.dll", CharSet=CharSet.Unicode)] public static extern IntPtr FindWindow(string c, string t);
  [DllImport("user32.dll")] public static extern bool PostMessage(IntPtr h, uint m, IntPtr w, IntPtr l);
  [DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
}
"@
$log = "$env:APPDATA\glide\log.txt"
$ok = $true; $shown = $false
foreach ($round in 1..3) {
  $p = Start-Process $Exe -PassThru
  Start-Sleep 7
  $tray = [W]::FindWindow("glide_tray", [NullString]::Value)
  if ($tray -eq [IntPtr]::Zero) { "round ${round}: no tray window"; $ok = $false; break }
  [void][W]::PostMessage($tray, 0x8014, 0, 0)          # open the panel
  foreach ($i in 1..150) { [void][W]::PostMessage($tray, 0x8002, 0, 0); Start-Sleep -Milliseconds 20 }  # refreshes
  Start-Sleep 2
  $panel = [W]::FindWindow("glide_panel", [NullString]::Value)
  $vis = [W]::IsWindowVisible($panel)
  "round ${round}: alive $(-not $p.HasExited), panel visible $vis"
  if ($vis) { $shown = $true }
  if ($p.HasExited) { $ok = $false } else { Stop-Process -Id $p.Id -Force; Start-Sleep 1 }
}
Get-Content $log -Tail 30
if ($ExpectCrash) { "crashed as expected: $(-not $ok)"; exit 0 }
if (-not $ok -or -not $shown) { exit 1 }
