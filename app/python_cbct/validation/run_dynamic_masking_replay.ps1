# Reproduces the dynamic channel masking acceptance replay (docs/DYNAMIC_CHANNEL_MASKING.md).
# Every private location is a parameter. Outputs stay in the private -Output folder.
param(
  [Parameter(Mandatory)] [string] $AnalysisPython,  # HE analysis environment with magpylib, numpy, scipy, pandas
  [Parameter(Mandatory)] [string] $HallWorktree,    # Hall checkout at 6c8aca9 (adopted December 1 analysis)
  [Parameter(Mandatory)] [string] $PrivateRoot,     # Hall data/private
  [Parameter(Mandatory)] [string] $App,             # release app.exe built from this commit
  [Parameter(Mandatory)] [string] $Output
)
$ErrorActionPreference = 'Stop'
$here = $PSScriptRoot
$session = "$HallWorktree/results/he_rot_20261201_corrected/session"
New-Item -ItemType Directory -Force "$Output/inputs" | Out-Null
# 1. Frozen inputs from the adopted Hall code: PRE geometry, background, calibration, adopted mask.
& $AnalysisPython -I "$here/export_dec01_replay_inputs.py" --hall $HallWorktree --private $PrivateRoot --out "$Output/inputs"
if ($LASTEXITCODE) { throw "export failed" }
# 2. Raw-only evidence, geometry-only conditioning freeze, then the replay of all frames.
& $App mask-replay --private $PrivateRoot --inputs "$Output/inputs" --session $session --out "$Output/replay" --phase all --stride 1
if ($LASTEXITCODE) { throw "replay failed" }
Get-FileHash -Algorithm SHA256 "$Output/replay/summary_all.json", $App | Format-Table -AutoSize
