#!/usr/bin/env python3
"""Параллельная загрузка GGUF с HF через Range-запросы (ускорение медленного CDN)."""
import concurrent.futures as cf
import os
import sys
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
URL = "https://huggingface.co/bartowski/Qwen_Qwen3.5-9B-GGUF/resolve/main/Qwen_Qwen3.5-9B-Q8_0.gguf"
OUT = ROOT / "models" / "qwen3.5-9b-q8_0.gguf"
CHUNKS = 12

def get_size():
    req = urllib.request.Request(URL, method="HEAD")
    with urllib.request.urlopen(req, timeout=20) as r:
        return int(r.headers["Content-Length"])

def fetch_range(i, start, end, part_path):
    expected = end - start + 1
    for attempt in range(8):
        have = os.path.getsize(part_path) if os.path.exists(part_path) else 0
        if have == expected:
            return i
        try:
            headers = {"Range": f"bytes={start + have}-{end}"} if have else {}
            req = urllib.request.Request(URL, headers=headers)
            mode = "ab" if have else "wb"
            with urllib.request.urlopen(req, timeout=60) as r, open(part_path, mode) as f:
                while True:
                    buf = r.read(1 << 20)
                    if not buf:
                        break
                    f.write(buf)
        except Exception as e:
            print(f"[part{i}] попытка {attempt+1}: {e}", file=sys.stderr)
    got = os.path.getsize(part_path)
    assert got == expected, f"part{i}: {got} != {expected}"
    return i

def main():
    OUT.parent.mkdir(parents=True, exist_ok=True)
    total = get_size()
    print(f"размер: {total/1e9:.2f} GB, потоков: {CHUNKS}")
    chunk = total // CHUNKS + 1
    parts = []
    tasks = []
    for i in range(CHUNKS):
        start = i * chunk
        end = min((i + 1) * chunk - 1, total - 1)
        if start > end:
            break
        p = f"{OUT}.part{i}"
        parts.append(p)
        tasks.append((i, start, end, p))
    with cf.ThreadPoolExecutor(max_workers=CHUNKS) as ex:
        for _ in ex.map(lambda t: fetch_range(*t), tasks):
            pass
    with open(OUT, "wb") as out:
        for p in parts:
            with open(p, "rb") as f:
                while True:
                    buf = f.read(1 << 22)
                    if not buf:
                        break
                    out.write(buf)
            os.remove(p)
    actual = os.path.getsize(OUT)
    assert actual == total, f"размер не сошёлся: {actual} != {total}"
    print(f"OK: {OUT} ({actual/1e9:.2f} GB)")

if __name__ == "__main__":
    main()
