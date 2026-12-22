# Runs reaper_smoke.lua in REAPER and checks what it produced.
# Called by .github/workflows/windows-test.yml after the plugins are installed into the
# system CLAP and VST3 folders. Exits non-zero when a plugin didn't load, its editor
# didn't open, or its render is silent or missing.
param(
  [Parameter(Mandatory = $true)][string]$Reaper,
  [Parameter(Mandatory = $true)][string]$Plugins,
  [Parameter(Mandatory = $true)][string]$Out
)
$ErrorActionPreference = "Stop"
New-Item -ItemType Directory -Force -Path $Out | Out-Null
$here = Split-Path -Parent $MyInvocation.MyCommand.Path

# A 3-second 440 Hz test tone at -12 dBFS for the effects.
$tone = Join-Path $Out "tone.wav"
python "$here\make_tone.py" $tone
if ($LASTEXITCODE -ne 0) { throw "couldn't write the test tone" }

$env:NOVA_SMOKE_OUT = $Out
$env:NOVA_SMOKE_TONE = $tone
$env:NOVA_SMOKE_PLUGINS = $Plugins
$env:NOVA_SMOKE_EDITOR_WAIT = "20"

$process = Start-Process -FilePath $Reaper -ArgumentList @("-new", "`"$here\reaper_smoke.lua`"") -PassThru

Add-Type -AssemblyName System.Windows.Forms, System.Drawing
function Save-Screenshot([string]$path) {
  $bounds = [System.Windows.Forms.Screen]::PrimaryScreen.Bounds
  $bitmap = New-Object System.Drawing.Bitmap $bounds.Width, $bounds.Height
  $graphics = [System.Drawing.Graphics]::FromImage($bitmap)
  $graphics.CopyFromScreen($bounds.Location, [System.Drawing.Point]::Empty, $bounds.Size)
  $bitmap.Save($path, [System.Drawing.Imaging.ImageFormat]::Png)
  $graphics.Dispose()
  $bitmap.Dispose()
}

$results = Join-Path $Out "results.json"
$deadline = (Get-Date).AddSeconds(240)
$shots = 0
while (-not (Test-Path $results) -and (Get-Date) -lt $deadline -and -not $process.HasExited) {
  Start-Sleep -Seconds 5
  # Screenshots while the editors are open (the script waits 20 s before rendering).
  if ($shots -lt 4) {
    try { Save-Screenshot (Join-Path $Out ("screen-{0}.png" -f $shots)) } catch { Write-Host "screenshot failed: $_" }
    $shots++
  }
}
Start-Sleep -Seconds 3
if (-not $process.HasExited) { Stop-Process -Id $process.Id -Force }

if (-not (Test-Path $results)) {
  Write-Host "::error::REAPER didn't finish the smoke script (see reaper-smoke.log and the screenshots)"
  exit 1
}
Get-Content $results
python "$here\check_renders.py" $results $Out
exit $LASTEXITCODE
