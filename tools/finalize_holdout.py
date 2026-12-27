"""Сборка независимо размеченного holdout и проверка его целостности."""
from __future__ import annotations

import csv
import json
from collections import Counter
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
CAL = ROOT / "data" / "calibration"
DROP_DUPLICATES = {"2026-12-11:7013", "2026-12-11:11692"}


def load_labels() -> dict[str, list[str]]:
    labels: dict[str, list[str]] = {}
    paths = [CAL / f"holdout-labels-{index:02d}.json" for index in range(1, 8)]
    paths.append(CAL / "holdout-labels-extra.json")
    for path in paths:
        for sample_id, label in json.loads(path.read_text(encoding="utf-8")).items():
            if sample_id in labels:
                raise ValueError(f"Повторная разметка {sample_id}")
            labels[sample_id] = label
    return labels


def distribution(rows: list[dict]) -> dict:
    return {
        "kind": dict(Counter(row["ref_kind"] for row in rows)),
        "direction": dict(Counter(row["ref_direction"] for row in rows)),
        "lang": dict(Counter(row["lang"] for row in rows)),
    }


def main() -> None:
    raw = json.loads((CAL / "2026-12-11-holdout-raw.json").read_text(encoding="utf-8"))
    replacements = json.loads((CAL / "holdout-extra-raw.json").read_text(encoding="utf-8"))
    crypto = json.loads((CAL / "2026-12-11-holdout-crypto-extra-raw.json").read_text(encoding="utf-8"))
    labels = load_labels()
    base = [row for row in raw if row["sample_id"] not in DROP_DUPLICATES] + replacements
    rows = base + crypto
    if len(base) != 150 or len(crypto) != 30 or len(rows) != 180:
        raise ValueError("Ожидалось 150 базовых и 30 крипто-примеров")
    if len({row["sample_id"] for row in rows}) != 180:
        raise ValueError("Примеры не уникальны")
    if {row["sample_id"] for row in rows} != (set(labels) - DROP_DUPLICATES):
        missing = (set(labels) - DROP_DUPLICATES) ^ {row["sample_id"] for row in rows}
        raise ValueError(f"Разметка не совпадает с примерами: {sorted(missing)}")
    for row in rows:
        direction, kind = labels[row["sample_id"]]
        if direction not in {"long", "short", "neutral"}:
            raise ValueError(direction)
        if kind not in {"signal", "macro", "press_release", "noise"}:
            raise ValueError(kind)
        row["ref_direction"] = direction
        row["ref_kind"] = kind
    rows.sort(key=lambda row: (row["published_at"], row["news_id"]))
    jsonl = CAL / "2026-12-11-holdout.jsonl"
    jsonl.write_text("".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows), encoding="utf-8")
    with (CAL / "2026-12-11-holdout.csv").open("w", encoding="utf-8", newline="") as target:
        writer = csv.DictWriter(target, fieldnames=[
            "sample_id", "news_id", "source", "lang", "published_at", "title", "summary",
            "ref_direction", "ref_kind",
        ])
        writer.writeheader()
        writer.writerows({key: row[key] for key in writer.fieldnames} for row in rows)
    meta = {
        "n": len(rows),
        "base_random_n": len(base),
        "crypto_supplement_n": len(crypto),
        "period_utc": "2026-12-06..2026-12-11",
        "selection_seed": 20261211,
        "replacement_seed": 20261212,
        "crypto_supplement_seed": 20261213,
        "selection": "150 случайных из сырых news без sentiment + 30 крипто-примеров; дедупы и старые k31 исключены",
        "labeler": "независимая ручная разметка Kimi по title+summary, без ответов локальных моделей",
        "excluded_near_duplicates": sorted(DROP_DUPLICATES),
        "distribution": distribution(rows),
        "base_distribution": distribution(base),
        "crypto_supplement_distribution": distribution(crypto),
        "prompt_changes_after_labeling": False,
    }
    (CAL / "2026-12-11-holdout.meta.json").write_text(
        json.dumps(meta, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(meta, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
