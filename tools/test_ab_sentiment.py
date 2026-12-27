#!/usr/bin/env python3
"""Юнит-тесты офлайн-контракта A/B-калибровки (без LLM и production БД)."""
import json
import tempfile
import unittest
from pathlib import Path

from ab_sentiment import load_jsonl_samples, metrics, parse_answer


class ParseAnswerTest(unittest.TestCase):
    def test_valid_i18n(self):
        answer = parse_answer(
            '{"direction":"short","confidence":0.85,"kind":"signal",'
            '"assets":["BTC"],"rationale":"Падение","title_ru":"Заголовок",'
            '"summary_ru":"Описание"}')
        self.assertEqual(answer["direction"], "short")
        self.assertEqual(answer["title_ru"], "Заголовок")
        self.assertEqual(answer["summary_ru"], "Описание")

    def test_invalid_summary_ru_rejected(self):
        self.assertIsNone(parse_answer(
            '{"direction":"short","confidence":0.85,"kind":"signal",'
            '"assets":["BTC"],"rationale":"Падение","title_ru":"Заголовок",'
            '"summary_ru":42}'))

    def test_invalid_enum_rejected(self):
        self.assertIsNone(parse_answer(
            '{"direction":"moon","confidence":1,"kind":"signal",'
            '"assets":[],"rationale":"x","title_ru":"x"}'))

    def test_confidence_clamped_like_rust(self):
        answer = parse_answer(
            '{"direction":"neutral","confidence":2,"kind":"noise",'
            '"assets":[],"rationale":"x","title_ru":"x"}')
        self.assertEqual(answer["confidence"], 1.0)

    def test_truncated_rationale_salvaged(self):
        answer = parse_answer(
            '{"direction":"long","confidence":0.6,"kind":"signal",'
            '"assets":["BTC"],"rationale":"Рост остатков')
        self.assertEqual(answer["rationale"], "Рост остатков")

    def test_missing_title_ru_uses_default(self):
        answer = parse_answer(
            '{"direction":"neutral","confidence":0,"kind":"noise",'
            '"assets":[],"rationale":"x"}')
        self.assertEqual(answer["title_ru"], "")
        self.assertEqual(answer["summary_ru"], "")


class MetricsTest(unittest.TestCase):
    def test_parse_failures_do_not_recurse_or_crash(self):
        rows = [{"dataset": "test", "ref_direction": "neutral", "ref_kind": "noise",
                 "lang": "ru", "title": "Заголовок", "parsed": None, "content": None,
                 "latency_ms": 1.0, "attempts": [{"response": None}]}]
        result = metrics(rows)
        self.assertEqual(result["schema_failures"], 1)
        self.assertEqual(result["by_dataset"]["test"]["n"], 1)
        self.assertEqual(result["direction_agreement"], 0)


class JsonlSamplesTest(unittest.TestCase):
    def test_independent_holdout_is_loaded_and_validated(self):
        rows = [
            {"sample_id": "h:1", "dataset": "holdout", "news_id": 1,
             "source": "test", "lang": "ru", "title": "A", "summary": "",
             "ref_direction": "short", "ref_kind": "signal"},
            {"sample_id": "h:2", "dataset": "holdout", "news_id": 2,
             "source": "test", "lang": "en", "title": "B", "summary": "s",
             "ref_direction": "neutral", "ref_kind": "noise"},
        ]
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "samples.jsonl"
            path.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")
            loaded = load_jsonl_samples(path)
            self.assertEqual(len(loaded), 2)
            self.assertEqual(loaded[1]["ref_kind"], "noise")
            path.write_text(json.dumps(rows[0]) + "\n" + json.dumps(rows[0]) + "\n", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "повтор sample_id"):
                load_jsonl_samples(path)


if __name__ == "__main__":
    unittest.main()
