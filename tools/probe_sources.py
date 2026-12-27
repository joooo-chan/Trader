"""Read-only: проверка RSS/JSON источников из config/trader.toml через системный curl."""
import concurrent.futures, json, subprocess, sys, tomllib
from pathlib import Path

UA = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126.0.0.0 Safari/537.36"
ROOT = Path(__file__).resolve().parents[1]
custom = []
for arg in sys.argv[1:]:
    if "=" in arg:
        name, url = arg.split("=", 1)
        custom.append({"id": name, "url": url})
wanted = {a for a in sys.argv[1:] if "=" not in a}
with open(ROOT / "config" / "trader.toml", "rb") as f:
    cfg = tomllib.load(f)
sources = [s for s in cfg["sources"] if not wanted or s["id"] in wanted] + custom
if wanted:
    missing = wanted - {s["id"] for s in cfg["sources"]}
    if missing:
        raise SystemExit(f"Неизвестные id: {sorted(missing)}")

def probe(src):
    url = src["url"]
    cmd = ["curl.exe", "-s", "-f", "-L", "-m", "25", "-A", UA,
           "--max-filesize", "2000000", "-o", "NUL", "-w",
           "%{http_code}\t%{size_download}\t%{time_total}", url]
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=35)
    out = p.stdout.strip().split("\t")
    return {
        "id": src["id"], "url": url, "exit": p.returncode,
        "http": int(out[0]) if len(out) == 3 and out[0].isdigit() else 0,
        "bytes": int(out[1]) if len(out) == 3 and out[1].isdigit() else 0,
        "time": float(out[2]) if len(out) == 3 else None,
        "error": p.stderr.strip()[-240:],
    }

with concurrent.futures.ThreadPoolExecutor(max_workers=6) as pool:
    rows = list(pool.map(probe, sources))
for row in rows:
    row["ok"] = row["exit"] == 0 and 200 <= row["http"] < 300 and row["bytes"] > 200
    print(json.dumps(row, ensure_ascii=False))
