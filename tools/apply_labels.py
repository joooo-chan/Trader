#!/usr/bin/env python3
"""Применяет ручную разметку Kimi (эталон v0) к калибровочному набору."""
import csv

# Переопределения от дефолта (neutral, noise). Формат: idx: (direction, kind)
L = {
    3:("neutral","macro"), 4:("neutral","macro"), 5:("neutral","macro"),
    7:("neutral","macro"), 8:("neutral","macro"),
    9:("short","signal"),           # ИИ/квантовая угроза BTC — драйвер страха
    11:("short","signal"),          # рекордный приток BTC на биржи = давление продаж
    12:("neutral","macro"),         # ЦБ про ИИ-пузырь
    13:("short","signal"),          # рекордная капитуляция, -$8 млрд
    16:("neutral","macro"),         # токенизация в Казахстане
    17:("short","signal"),          # пик объёмов Binance, перевес продавцов
    18:("short","signal"),          # рекордные зафиксированные убытки $4 млрд
    19:("short","signal"),          # Бутерин: Ethereum уязвим (asset=ETH)
    20:("neutral","macro"), 21:("neutral","macro"),
    31:("long","signal"),           # Starknet +60% на смене руководства
    34:("short","signal"),          # почему падает BTC: плечи и киты продают
    35:("short","signal"),          # аналитик: $52k → $40k
    37:("long","signal"),           # квантовая паника преувеличена (контр-нарратив)
    38:("neutral","macro"),
    39:("long","signal"),           # «судного дня не будет»
    40:("short","signal"),          # причины обвала BTC
    42:("neutral","macro"),
    43:("short","signal"),          # страх перед ИИ → продают BTC
    44:("short","signal"),          # OI фьючерсов на пике со времён FTX + продавцы
    45:("neutral","press_release"), # ViaBTC Blockchain Life
    46:("short","signal"),          # BTC ниже $51k, покупатели в убытке
    47:("neutral","macro"), 48:("neutral","press_release"),
    49:("neutral","macro"),
    50:("long","signal"),           # пробой $55k сломает цикл
    51:("long","signal"),           # Маск: BTC пока в безопасности
    52:("neutral","macro"), 53:("neutral","macro"), 55:("neutral","macro"),
    56:("neutral","macro"),
    59:("neutral","signal"),        # Уолл-стрит + крипта, но спрос слабый
    # ТАСС/Интерфакс/WSJ: почти всё — noise; макро, релевантное рынкам:
    80:("neutral","macro"),   # Китай-США торговый диалог
    118:("neutral","macro"),  # ФРГ тарифы на энергию
    127:("neutral","macro"),  # ЕК просится на переговоры по Украине
    153:("neutral","macro"),  # заявление РФ/Белоруссии по НАТО
    159:("neutral","macro"),  # Citi: прогноз Stoxx 600
    180:("neutral","macro"),  # ЦБ: реструктуризация кредитов
    182:("neutral","macro"),  # ЦБ: антициклическая надбавка
    # CNBC
    183:("long","macro"),     # слабый рынок труда США → довишный Фед → риск-он
    185:("short","signal"),   # BTC у $50k после «крупнейшей капитуляции»
    187:("short","signal"),   # распродажа BTC бьёт по займу Trump Media
    194:("short","macro"),    # чипы/neocloud падают на слабой выручке OpenAI
    196:("neutral","macro"),  # Трамп и Warsh перед заседанием ФРС
    197:("neutral","macro"),  # Калининград как точка напряжения НАТО
    200:("neutral","macro"),  # редкоземы Индонезии
    214:("neutral","macro"),  # китайский девелопер: огромный убыток
    216:("neutral","macro"),  # диверсия кабеля, ответ НАТО
    220:("neutral","macro"),  # Красное море
    222:("neutral","macro"),  # Трамп/Колумбия: конец тарифного конфликта
    224:("neutral","macro"),  # модель экономики Германии сломана
    231:("neutral","macro"),  # Пекин готов говорить с командой Трампа
}

src = "data/calibration/2026-12-04.csv"
dst = "data/calibration/2026-12-04-labeled.csv"
rows = list(csv.DictReader(open(src, encoding="utf-8-sig")))
for i, r in enumerate(rows):
    d, k = L.get(i, ("neutral", "noise"))
    r["direction"], r["kind"] = d, k
    r["labeled_by"] = "kimi-frontier-v0"

with open(dst, "w", newline="", encoding="utf-8-sig") as f:
    w = csv.DictWriter(f, fieldnames=list(rows[0].keys()))
    w.writeheader()
    w.writerows(rows)

from collections import Counter
print("разметка:", Counter((r["direction"], r["kind"]) for r in rows))
print("OK →", dst)
