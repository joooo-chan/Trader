#!/usr/bin/env python3
"""Схема операционной модели trader: автономный контур + наблюдение + чат-управление"""
import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
from matplotlib.patches import FancyBboxPatch, FancyArrowPatch
import os
from pathlib import Path

OUT = Path(__file__).resolve().parents[1] / "наработки" / "img"
GREEN, RED, BLUE, GRAY, AMBER, PURPLE = "#16a34a", "#dc2626", "#2563eb", "#64748b", "#d97706", "#7c3aed"
plt.rcParams.update({"font.family": "DejaVu Sans", "font.size": 11,
                     "figure.facecolor": "white"})

fig, ax = plt.subplots(figsize=(12, 6.4))
ax.axis("off"); ax.set_xlim(0, 1); ax.set_ylim(0, 1)

def box(x, y, w, h, label, color, fs=10, bold_first=False, fc="white"):
    ax.add_patch(FancyBboxPatch((x, y), w, h, boxstyle="round,pad=0.012", fc=fc, ec=color, lw=1.6))
    ax.text(x + w/2, y + h/2, label, ha="center", va="center", fontsize=fs, color="#1e293b")

def arrow(x1, y1, x2, y2, color=GRAY, style="-|>", lw=1.8, ls="-"):
    ax.add_patch(FancyArrowPatch((x1, y1), (x2, y2), arrowstyle=style,
                                 mutation_scale=18, color=color, lw=lw, linestyle=ls))

ax.text(0.5, 0.965, "Операционная модель trader: владелец — не в критическом пути",
        ha="center", fontsize=14, fontweight="bold")

# --- автономный контур (левая большая зона) ---
ax.add_patch(FancyBboxPatch((0.03, 0.16), 0.50, 0.70, boxstyle="round,pad=0.015",
                            fc="#f8fafc", ec=BLUE, lw=2))
ax.text(0.28, 0.82, "АВТОНОМНЫЙ КОНТУР (24/7, без участия человека)", ha="center",
        color=BLUE, fontsize=11, fontweight="bold")

box(0.06, 0.60, 0.20, 0.15, "ingest\nRSS/API → SQLite", BLUE, 9.5)
box(0.33, 0.60, 0.17, 0.15, "sentiment\nкаскад LLM\n(5070 Ti)", PURPLE, 9.5)
box(0.06, 0.36, 0.20, 0.15, "strategy →\nRISK → exec\n(жёсткие лимиты)", GREEN, 9.5)
box(0.33, 0.36, 0.17, 0.15, "Hyperliquid\nстопы — НА БИРЖЕ\nagent key без вывода", AMBER, 9)
box(0.175, 0.19, 0.21, 0.11, "SQLite: журнал всего", GRAY, 9.5)

arrow(0.16, 0.60, 0.16, 0.52, BLUE)      # ingest -> strategy
arrow(0.415, 0.60, 0.415, 0.52, PURPLE)  # sentiment -> venue side? actually sentiment -> strategy
arrow(0.33, 0.675, 0.26, 0.675, PURPLE)  # sentiment -> ingest/strategy path
arrow(0.26, 0.435, 0.33, 0.435, GREEN)   # strategy -> venue
arrow(0.20, 0.36, 0.24, 0.30, GRAY)      # strategy -> sqlite
ax.text(0.28, 0.10, "Стоп-лосс живёт на бирже (trigger-ордер), не в боте:\nвыключенная машина ≠ голая позиция", ha="center",
        fontsize=9, color=AMBER, fontweight="bold")

# --- наблюдение (верх справа) ---
ax.add_patch(FancyBboxPatch((0.58, 0.55), 0.39, 0.31, boxstyle="round,pad=0.015",
                            fc="#f0f9ff", ec=BLUE, lw=1.6))
ax.text(0.775, 0.82, "НАБЛЮДЕНИЕ (пассивно, 0 обязательных действий)", ha="center",
        color=BLUE, fontsize=10.5, fontweight="bold")
box(0.60, 0.60, 0.17, 0.15, "Дашборд\nlocalhost + Tailscale\n(с телефона)", BLUE, 9)
box(0.80, 0.60, 0.15, 0.15, "Кривая баланса,\nпозиции, «почему»\nкаждого решения", GRAY, 9)
arrow(0.50, 0.66, 0.60, 0.66, BLUE)      # контур -> дашборд

# --- управление через чат (низ справа) ---
ax.add_patch(FancyBboxPatch((0.58, 0.16), 0.39, 0.31, boxstyle="round,pad=0.015",
                            fc="#faf5ff", ec=PURPLE, lw=1.6))
ax.text(0.775, 0.43, "УПРАВЛЕНИЕ (этот чат + автоматизации)", ha="center",
        color=PURPLE, fontsize=10.5, fontweight="bold")
box(0.60, 0.21, 0.17, 0.15, "Чат с Kimi:\n«статус», «пауза»,\n«отчёт за неделю»", PURPLE, 9)
box(0.80, 0.21, 0.15, 0.15, "Cron:\nутренний дайджест,\nалерты критичного", GRAY, 9)
arrow(0.58, 0.31, 0.385, 0.28, PURPLE)   # чат -> sqlite/контур
arrow(0.385, 0.24, 0.58, 0.24, PURPLE, ls="--")  # и обратно (чтение)

# --- владелец ---
box(0.66, 0.90, 0.22, 0.06, "ВЛАДЕЛЕЦ: ~10 мин в неделю", RED, 10)
arrow(0.77, 0.90, 0.77, 0.87, RED)
arrow(0.77, 0.55, 0.77, 0.48, RED)

plt.tight_layout()
plt.savefig(f"{OUT}/ops-scheme.png", dpi=160)
print("OK")
