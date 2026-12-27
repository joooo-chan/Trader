"""Формирование свежего holdout только из сырых новостей SQLite (read-only)."""
from __future__ import annotations

import csv
import json
import random
import re
import sqlite3
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
DB = ROOT / "data" / "trader.db"
K31 = ROOT / "data" / "calibration" / "2026-12-06-k31.csv"
OUT = ROOT / "data" / "calibration" / "2026-12-11-holdout-raw.json"
START = 1_796_515_200  # 2026-12-06 00:00:00 UTC
COUNT = 160


def normalize_title(text: str) -> str:
    return re.sub(r"\s+", " ", text.strip().casefold())


def main() -> None:
    with K31.open(encoding="utf-8-sig", newline="") as source:
        old_ids = {int(row["news_id"]) for row in csv.DictReader(source, delimiter=";")}
    uri = DB.resolve().as_uri() + "?mode=ro"
    with sqlite3.connect(uri, uri=True) as conn:
        rows = conn.execute(
            "SELECT id, source, lang, published_at, title, COALESCE(summary, '') "
            "FROM news WHERE published_at >= ? ORDER BY id", (START,)
        ).fetchall()
    candidates = []
    seen_titles = set()
    for news_id, source, lang, published_at, title, summary in rows:
        normalized = normalize_title(title)
        if news_id in old_ids or normalized in seen_titles:
            continue
        seen_titles.add(normalized)
        candidates.append({
            "sample_id": f"2026-12-11:{news_id}",
            "dataset": "2026-12-11-holdout",
            "news_id": news_id,
            "source": source,
            "lang": lang,
            "published_at": published_at,
            "title": title,
            "summary": summary,
        })
    random.Random(20261211).shuffle(candidates)
    selected = candidates[:COUNT]
    selected.sort(key=lambda row: (row["published_at"], row["news_id"]))
    if len(selected) != COUNT:
        raise RuntimeError(f"Недостаточно свежих уникальных новостей: {len(selected)}")
    OUT.write_text(json.dumps(selected, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps({"output": str(OUT), "n": len(selected), "candidates": len(candidates)}, ensure_ascii=False))


if __name__ == "__main__":
    main()
