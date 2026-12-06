# Uygulama açık/kapalı kaynak kullanımı ölçümü.
# 1) monkvm kapalıyken:  .\perf.ps1 -Seconds 120 -Label kapali
# 2) monkvm açıkken:     .\perf.ps1 -Seconds 120 -Label acik
# Aynı oyun/sahne veya aynı masaüstü kullanımıyla çalıştır.  FPS / 1% low /
# frametime için PresentMon veya CapFrameX'i aynı süre boyunca çalıştır.
param([int]$Seconds = 60, [string]$Label = "olcum")
$out = Join-Path $env:APPDATA "monkvm\perf-$Label-$(Get-Date -Format yyyyMMdd-HHmmss).csv"
$counters = @(
  '\Processor(_Total)\% Processor Time',
  '\Memory\Available MBytes',
  '\Network Interface(*)\Bytes Total/sec',
  '\GPU Engine(*engtype_3D)\Utilization Percentage',
  '\Process(monkvm)\% Processor Time',
  '\Process(monkvm)\Working Set - Private',
  '\Process(monkvm)\Thread Count'
)
Get-Counter -Counter $counters -SampleInterval 1 -MaxSamples $Seconds -ErrorAction SilentlyContinue |
  Export-Counter -Path $out -FileFormat CSV -Force
"Yazıldı: $out"
