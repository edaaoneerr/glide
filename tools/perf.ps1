# Uygulama açık/kapalı kaynak kullanımı ölçümü.
# 1) glide kapalıyken:  .\perf.ps1 -Seconds 120 -Label kapali
# 2) glide açıkken:     .\perf.ps1 -Seconds 120 -Label acik
# Aynı oyun/sahne veya aynı masaüstü kullanımıyla çalıştır.  FPS / 1% low /
# frametime için PresentMon veya CapFrameX'i aynı süre boyunca çalıştır.
param([int]$Seconds = 60, [string]$Label = "olcum")
$out = Join-Path $env:APPDATA "glide\perf-$Label-$(Get-Date -Format yyyyMMdd-HHmmss).csv"
$counters = @(
  '\Processor(_Total)\% Processor Time',
  '\Memory\Available MBytes',
  '\Network Interface(*)\Bytes Total/sec',
  '\GPU Engine(*engtype_3D)\Utilization Percentage',
  '\Process(glide)\% Processor Time',
  '\Process(glide)\Working Set - Private',
  '\Process(glide)\Thread Count'
)
Get-Counter -Counter $counters -SampleInterval 1 -MaxSamples $Seconds -ErrorAction SilentlyContinue |
  Export-Counter -Path $out -FileFormat CSV -Force
"Yazıldı: $out"
