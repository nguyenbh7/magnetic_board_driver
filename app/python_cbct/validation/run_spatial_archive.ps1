# Reruns the spatial detector on the eight archived scans and compares each
# result with the frozen Hall extended_detector reference (0.01 mm tolerance).
# All scan, reference and output locations are parameters; nothing private is
# stored in this repository. See ../SPATIAL_VALIDATION.md.
param(
  [Parameter(Mandatory)] [string] $Python,        # Hall tools/cbct_bridge/.venv python.exe
  [Parameter(Mandatory)] [string] $PrivateRoot,   # Hall data/private
  [Parameter(Mandatory)] [string] $Nov12Dir,      # folder holding CBCT20261112{A..D}.zip
  [Parameter(Mandatory)] [string] $MannequinRegions, # Hall 6c8aca9 tools/cbct_bridge/region_configs/gk_mannequin_202611.json
  [Parameter(Mandatory)] [string] $Output
)
$ErrorActionPreference = 'Continue'
$app = Split-Path -Parent $PSScriptRoot
$ref = "$PrivateRoot/gk_20261201/derived/extended_detector"
$stage = "$app/region_configs/rotation_stage_20261201.json"
$cases = @(
  @('d', "$PrivateRoot/gk_20261201/CBCT_12012026d", $stage),
  @('e', "$PrivateRoot/gk_20261201/CBCT_12012026e", $stage),
  @('nov06_A', "$PrivateRoot/gk_20261106/CBCT1106A", $MannequinRegions),
  @('nov06_B', "$PrivateRoot/gk_20261106/CBCT1106B", $MannequinRegions),
  @('nov12_A', "$Nov12Dir/CBCT20261112A.zip", $MannequinRegions),
  @('nov12_B', "$Nov12Dir/CBCT20261112B.zip", $MannequinRegions),
  @('nov12_C', "$Nov12Dir/CBCT20261112C.zip", $MannequinRegions),
  @('nov12_D', "$Nov12Dir/CBCT20261112D.zip", $MannequinRegions)
)
New-Item -ItemType Directory -Force $Output | Out-Null
foreach ($c in $cases) {
  $label, $scan, $regions = $c
  $dir = "$Output/$label"
  $sw = [Diagnostics.Stopwatch]::StartNew()
  & $Python -u "$app/cbct_detect.py" $scan --output $dir --detector-variant spatial --regions $regions *> "$Output/$label.log"
  $code = $LASTEXITCODE
  $sw.Stop()
  & $Python "$app/compare_spatial_detections.py" "$dir/detections.json" "$ref/${label}_weighted/detections.json" > "$Output/$label.compare.json"
  "{0} exit={1} seconds={2:N1} compare_exit={3}" -f $label, $code, $sw.Elapsed.TotalSeconds, $LASTEXITCODE | Tee-Object -Append "$Output/summary.txt"
}
