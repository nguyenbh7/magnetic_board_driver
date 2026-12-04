"""Legacy parity: base and new detector output folders must agree exactly,
apart from wall-clock timing fields and the output folder path itself."""
import hashlib
import json
import sys
from pathlib import Path

TIMING = {"stage_timing_seconds", "total_timing_seconds", "timing_seconds", "elapsed_seconds"}


def scrub(value, base, new):
    if isinstance(value, dict):
        return {k: scrub(v, base, new) for k, v in value.items() if k not in TIMING and "timing" not in k}
    if isinstance(value, list):
        return [scrub(v, base, new) for v in value]
    if isinstance(value, str):
        return value.replace(str(new), "<OUT>").replace(str(base), "<OUT>")
    return value


base, new = Path(sys.argv[1]), Path(sys.argv[2])
a = scrub(json.loads((base / "detections.json").read_text()), base, new)
b = scrub(json.loads((new / "detections.json").read_text()), base, new)
files = sorted({p.relative_to(base).as_posix() for p in base.rglob("*") if p.is_file()}
               | {p.relative_to(new).as_posix() for p in new.rglob("*") if p.is_file()})
differ = []
for name in files:
    pa, pb = base / name, new / name
    if not (pa.is_file() and pb.is_file()):
        differ.append(f"{name}: missing on one side")
    elif name.endswith((".csv", ".tsv", ".txt")) and pa.read_bytes() != pb.read_bytes():
        differ.append(f"{name}: bytes differ")
same = a == b
print(json.dumps({"case": f"{base.parent.parent.name}/{base.parent.name}", "detections_json_identical": same,
                  "status": b.get("status"), "counts": b.get("counts"), "files_compared": len(files),
                  "table_differences": differ}))
