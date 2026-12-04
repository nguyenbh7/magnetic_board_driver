# Runs the legacy detectors from a base checkout (3f27faf) and from this
# checkout on the same scans and compares the outputs exactly, ignoring timing
# fields and the output path. See ../SPATIAL_VALIDATION.md.
param(
  [Parameter(Mandatory)] [string] $Python,
  [Parameter(Mandatory)] [string] $BaseApp,      # app/python_cbct of `git worktree`/`git archive` at 3f27faf
  [Parameter(Mandatory)] [string] $PrivateRoot,
  [Parameter(Mandatory)] [string] $Nov12Dir,
  [Parameter(Mandatory)] [string] $Output
)
$ErrorActionPreference = 'Continue'
$new = Split-Path -Parent $PSScriptRoot
$cmp = "$PSScriptRoot/compare_legacy_outputs.py"
$scans = [ordered]@{
  'd' = "$PrivateRoot/gk_20261201/CBCT_12012026d"; 'e' = "$PrivateRoot/gk_20261201/CBCT_12012026e"
  'nov06_A' = "$PrivateRoot/gk_20261106/CBCT1106A"; 'nov06_B' = "$PrivateRoot/gk_20261106/CBCT1106B"
  'nov12_A' = "$Nov12Dir/CBCT20261112A.zip"; 'nov12_B' = "$Nov12Dir/CBCT20261112B.zip"
  'nov12_C' = "$Nov12Dir/CBCT20261112C.zip"; 'nov12_D' = "$Nov12Dir/CBCT20261112D.zip"
}
$jobs = @()
foreach ($label in $scans.Keys) { $jobs += ,@('optimized', $label) }
foreach ($label in @('d', 'nov12_A')) { $jobs += ,@('original', $label); $jobs += ,@('hybrid', $label) }
New-Item -ItemType Directory -Force $Output | Out-Null
foreach ($j in $jobs) {
  $variant, $label = $j
  foreach ($side in @('base', 'new')) {
    $src = if ($side -eq 'base') { $BaseApp } else { $new }
    $dir = "$Output/$variant/$label/$side"
    New-Item -ItemType Directory -Force "$Output/$variant/$label" | Out-Null
    $sw = [Diagnostics.Stopwatch]::StartNew()
    & $Python -u "$src/cbct_detect.py" $scans[$label] --output $dir --detector-variant $variant *> "$dir.log"
    "{0} {1} {2} exit={3} seconds={4:N1}" -f $variant, $label, $side, $LASTEXITCODE, $sw.Elapsed.TotalSeconds | Tee-Object -Append "$Output/summary.txt"
  }
  & $Python $cmp "$Output/$variant/$label/base" "$Output/$variant/$label/new" | Tee-Object -Append "$Output/summary.txt"
}
