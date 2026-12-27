#!/usr/bin/env python3
"""Графики для отчёта 05-нюансы-ии-автоторговли.md"""
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import matplotlib.patches as mpatches
from matplotlib.patches import FancyBboxPatch, FancyArrowPatch
import numpy as np
import os
from pathlib import Path

OUT = Path(__file__).resolve().parents[1] / "наработки" / "img"
os.makedirs(OUT, exist_ok=True)

GREEN, RED, BLUE, GRAY, AMBER = "#16a34a", "#dc2626", "#2563eb", "#64748b", "#d97706"
plt.rcParams.update({
    "font.family": "DejaVu Sans", "font.size": 11,
    "axes.edgecolor": "#cbd5e1", "axes.linewidth": 0.8,
    "figure.facecolor": "white", "axes.facecolor": "white",
})

# ---------- 1. Alpha Arena: финальные результаты ----------
models = ["Qwen 3 Max", "DeepSeek V3.1", "Claude Sonnet 4.5", "Gemini 2.5 Pro", "Grok 4", "GPT-5"]
rets = [22.31, 4.89, -42.01, -45.55, -57.92, -58.74]
colors = [GREEN if r > 0 else RED for r in rets]

fig, ax = plt.subplots(figsize=(9, 4.8))
bars = ax.bar(models, rets, color=colors, width=0.62, zorder=3)
ax.axhline(0, color="#334155", lw=1)
for b, r in zip(bars, rets):
    ax.text(b.get_x() + b.get_width()/2, r + (2.5 if r > 0 else -4.5),
            f"{r:+.1f}%", ha="center", fontsize=11, fontweight="bold",
            color=GREEN if r > 0 else RED)
ax.set_title("Alpha Arena Season 1 (18.10–03.11.2025): реальные $10 000 на модель,\nкрипто-перпы на Hyperliquid — итог за 17 дней", fontsize=12, fontweight="bold")
ax.set_ylabel("Доходность, %")
ax.set_ylim(-75, 35)
ax.grid(axis="y", color="#e2e8f0", zorder=0)
ax.text(0.99, 0.03, "В плюсе: 2 из 6. Данные: nof1.ai / traderank.ai",
        transform=ax.transAxes, ha="right", fontsize=9, color=GRAY)
plt.xticks(fontsize=10)
plt.tight_layout()
plt.savefig(f"{OUT}/alpha-arena.png", dpi=160)
plt.close()

# ---------- 2. Waterfall ликвидаций на Hyperliquid ----------
fig, ax = plt.subplots(figsize=(10, 5.2))
ax.axis("off")

steps = [
    ("1. Ликвидация на стакане", "маржа < maintenance →\nмаркет-ордера в стакан;\nостаток залога — трейдеру", BLUE),
    ("2. Backstop (HLP vault)", "эквити < ⅔ maintenance margin →\nпозицию забирает liquidator\nvault страхового фонда", AMBER),
    ("3. ADL (auto-deleveraging)", "эквити ушло в минус →\nпринудительное закрытие\nПРИБЫЛЬНЫХ позиций с другой\nстороны (очередь: профит × плечо)", RED),
]
x0, w, h, gap = 0.04, 0.27, 0.42, 0.05
for i, (title, body, color) in enumerate(steps):
    x = x0 + i * (w + gap)
    y = 0.38
    box = FancyBboxPatch((x, y), w, h, boxstyle="round,pad=0.015",
                         fc=color, ec="none", alpha=0.92)
    ax.add_patch(box)
    ax.text(x + w/2, y + h - 0.07, title, ha="center", color="white",
            fontsize=12, fontweight="bold")
    ax.text(x + w/2, y + h/2 - 0.09, body, ha="center", color="white", fontsize=10)
    if i < 2:
        ax.add_patch(FancyArrowPatch((x + w + 0.008, y + h/2), (x + w + gap - 0.008, y + h/2),
                                     arrowstyle="-|>", mutation_scale=22, color="#334155"))
ax.text(0.5, 0.93, "Трёхступенчатый водопад ликвидаций на Hyperliquid", ha="center",
        fontsize=13, fontweight="bold")
ax.text(0.5, 0.24, "10–11.10.2025: ADL впервые за 2+ года закрыл ~$2,1 млрд позиций за 12 минут —\nв том числе прибыльные шорты посреди крэша. В начале очереди ADL — самые прибыльные\nи самые высокоплечевые позиции; плечо ≤2x отодвигает нас в конец очереди.",
        ha="center", fontsize=10, color="#334155")
ax.text(0.5, 0.06, "Источники: Hyperliquid Docs, hyperfolio.fun, guardian.security, Gauntlet",
        ha="center", fontsize=9, color=GRAY)
ax.set_xlim(0, 1); ax.set_ylim(0, 1)
plt.tight_layout()
plt.savefig(f"{OUT}/liquidation-waterfall.png", dpi=160)
plt.close()

# ---------- 3. Defense-in-depth: граница доверия ----------
fig, ax = plt.subplots(figsize=(11, 5.6))
ax.axis("off")

# зона недоверенного (левая)
untrusted = FancyBboxPatch((0.02, 0.16), 0.42, 0.62, boxstyle="round,pad=0.01",
                           fc="#fef2f2", ec=RED, ls="--", lw=1.5)
ax.add_patch(untrusted)
ax.text(0.23, 0.72, "НЕДОВЕРЕННАЯ ЗОНА", ha="center", color=RED, fontsize=11, fontweight="bold")
ax.text(0.23, 0.20, "LLM читает чужой текст.\nPrompt injection не патчится —\nтолько сдерживается.", ha="center", fontsize=9, color=RED)

boxes_u = [
    ("Новости (RSS/API)\n= потенциально враждебный текст", 0.52),
    ("LLM-классификатор\nТОЛЬКО JSON: direction,\nconfidence, kind. Ноль тулзов,\nноль ключей, ноль сети", 0.30),
]
for label, y in boxes_u:
    b = FancyBboxPatch((0.05, y), 0.36, 0.16, boxstyle="round,pad=0.01", fc="white", ec=RED, lw=1.2)
    ax.add_patch(b)
    ax.text(0.23, y + 0.08, label, ha="center", va="center", fontsize=9.5)
ax.add_patch(FancyArrowPatch((0.23, 0.52), (0.23, 0.47), arrowstyle="-|>", mutation_scale=18, color=RED))

# граница
ax.plot([0.48, 0.48], [0.10, 0.85], color="#334155", lw=2.5)
ax.text(0.48, 0.87, "ГРАНИЦА ДОВЕРИЯ: только валидированный JSON переходит её", ha="center",
        fontsize=10, fontweight="bold", color="#334155")

# доверенная зона
trusted = FancyBboxPatch((0.52, 0.16), 0.46, 0.62, boxstyle="round,pad=0.01",
                         fc="#f0fdf4", ec=GREEN, lw=1.5)
ax.add_patch(trusted)
ax.text(0.75, 0.72, "ДОВЕРЕННАЯ ЗОНА (детерминированный код)", ha="center", color=GREEN, fontsize=11, fontweight="bold")

boxes_t = [
    ("Risk manager: лимиты, плечо ≤2x,\nстопы, дневной стоп, kill-switch.\nНет штампа risk → ордер не существует", 0.52),
    ("Exec: agent wallet БЕЗ права вывода,\nидемпотентные ордера, reconcile", 0.30),
]
for label, y in boxes_t:
    b = FancyBboxPatch((0.55, y), 0.40, 0.16, boxstyle="round,pad=0.01", fc="white", ec=GREEN, lw=1.2)
    ax.add_patch(b)
    ax.text(0.75, y + 0.08, label, ha="center", va="center", fontsize=9.5)
ax.add_patch(FancyArrowPatch((0.41, 0.38), (0.55, 0.38), arrowstyle="-|>", mutation_scale=18, color="#334155"))
ax.add_patch(FancyArrowPatch((0.75, 0.52), (0.75, 0.47), arrowstyle="-|>", mutation_scale=18, color=GREEN))

ax.text(0.5, 0.06, "Паттерн из исследований (OWASP LLM01, arXiv 2606.28679): модель предлагает — детерминированный PDP/PEP разрешает",
        ha="center", fontsize=9.5, color=GRAY)
ax.set_xlim(0, 1); ax.set_ylim(0, 1)
plt.tight_layout()
plt.savefig(f"{OUT}/defense-in-depth.png", dpi=160)
plt.close()

print("OK:", os.listdir(OUT))
