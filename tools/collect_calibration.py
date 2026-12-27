#!/usr/bin/env python3
"""
tools/collect_calibration.py — собирает текущие заголовки из RSS-лент
в CSV-заготовку для ручной разметки (эталон калибровки классификатора, этап 1).

Использование: python tools/collect_calibration.py
Результат: data/calibration/YYYY-MM-DD.csv  (колонки direction/kind пустые — разметка руками)
"""
import csv
import datetime
import os
import re
import sys
import urllib.request
import xml.etree.ElementTree as ET
from html import unescape

SOURCES = [
    ("forklog", "https://forklog.com/feed", "ru"),
    ("coinspot", "https://coinspot.io/feed", "ru"),
    ("beincrypto_ru", "https://beincrypto.ru/feed/", "ru"),
    ("tass", "https://tass.ru/rss/v2.xml", "ru"),
    ("interfax", "https://www.interfax.ru/rss.asp", "ru"),
    ("cnbc", "https://www.cnbc.com/id/100003114/device/rss/rss.html", "en"),
    ("wsj_world", "https://feeds.a.dj.com/rss/RSSWorldNews.xml", "en"),
]

UA = {"User-Agent": "trader/0.1 (calibration collector)"}
OUT_DIR = os.path.join(os.path.dirname(__file__), "..", "data", "calibration")


def clean(s: str) -> str:
    s = re.sub(r"<[^>]+>", " ", unescape(s or ""))
    return re.sub(r"\s+", " ", s).strip()


def fetch(url: str) -> bytes:
    req = urllib.request.Request(url, headers=UA)
    with urllib.request.urlopen(req, timeout=15) as r:
        return r.read()


def parse_feed(xml_bytes: bytes):
    root = ET.fromstring(xml_bytes)
    items = []
    # RSS 2.0
    for item in root.iter("item"):
        title = item.findtext("title") or ""
        link = item.findtext("link") or ""
        desc = item.findtext("description") or ""
        pub = item.findtext("pubDate") or ""
        items.append((clean(title), clean(link), clean(desc)[:600], pub))
    # Atom
    ns = {"a": "http://www.w3.org/2005/Atom"}
    for entry in root.iter("{http://www.w3.org/2005/Atom}entry"):
        title = entry.findtext("a:title", default="", namespaces=ns)
        link_el = entry.find("a:link", ns)
        link = link_el.get("href", "") if link_el is not None else ""
        desc = entry.findtext("a:summary", default="", namespaces=ns)
        pub = entry.findtext("a:published", default="", namespaces=ns)
        items.append((clean(title), clean(link), clean(desc)[:600], pub))
    return items


def main():
    os.makedirs(OUT_DIR, exist_ok=True)
    today = datetime.date.today().isoformat()
    out_path = os.path.join(OUT_DIR, f"{today}.csv")
    rows, seen = [], set()

    for src, url, lang in SOURCES:
        try:
            items = parse_feed(fetch(url))
        except Exception as e:
            print(f"[warn] {src}: {e}", file=sys.stderr)
            continue
        for title, link, desc, pub in items:
            if not title:
                continue
            key = re.sub(r"\W+", "", title.lower())
            if key in seen:
                continue
            seen.add(key)
            rows.append({
                "source": src, "lang": lang, "published": pub,
                "title": title, "summary": desc, "url": link,
                "direction": "", "kind": "",  # ← ручная разметка
            })

    with open(out_path, "w", newline="", encoding="utf-8-sig") as f:
        w = csv.DictWriter(f, fieldnames=list(rows[0].keys()) if rows else
                           ["source", "lang", "published", "title", "summary", "url", "direction", "kind"])
        w.writeheader()
        w.writerows(rows)
    print(f"OK: {len(rows)} заголовков → {out_path}")


if __name__ == "__main__":
    main()
