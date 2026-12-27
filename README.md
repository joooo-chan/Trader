<div align="center">
  <img src="docs/assets/banner.svg" alt="Trader" width="100%">

  # Trader

  **Объяснимая алгоритмическая торговля с жёстким риск-менеджментом**

  [![CI](https://github.com/joooo-chan/Trader/actions/workflows/ci.yml/badge.svg)](https://github.com/joooo-chan/Trader/actions/workflows/ci.yml)
  [![License: MIT](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
  [![Rust](https://img.shields.io/badge/rust-stable-orange.svg)](Cargo.toml)
  [![Platform](https://img.shields.io/badge/platform-Windows-blue.svg)](#быстрый-старт)

</div>

> **Экспериментальный исследовательский проект.** Не обещает прибыль и не является финансовой рекомендацией. Сначала используйте paper trading и testnet. Реальное исполнение по умолчанию выключено.

## Что это

Trader собирает новости и рыночные данные, классифицирует сигналы через локальную LLM, принимает торговые решения детерминированным кодом и объясняет каждое действие в журнале. Деньги и лимиты находятся вне промпта модели.

### Возможности

- **Новостной контур** — RSS/API, дедупликация и хранение в SQLite.
- **Локальный сентимент** — OpenAI-совместимый сервер `llama-server`; внешний API не обязателен.
- **Риск-менеджмент** — лимиты позиций, ATR-стопы, трейлинг, дневной стоп и kill-switch.
- **Точные денежные расчёты** — `rust_decimal` для цен, размеров и денежных величин.
- **Paper / testnet / mainnet** — разделённые режимы и журналы исполнения.
- **Hyperliquid** — идемпотентные ордера, reconciliation и обработка частичных исполнений.
- **Веб-дашборд** — баланс, позиции, решения, veto и состояние компонентов.

## Архитектура

```text
Новости / API ──► ingest ──► SQLite ◄── market-data ◄── Hyperliquid WS
                              │
                              ▼
                        sentiment / LLM
                              │ сигнал
                              ▼
                       риск-менеджер ──► veto / intent
                              │
                              ▼
                    paper / testnet / mainnet
                              │
                              ▼
                        web dashboard
```

Подробности: [архитектура](docs/ARCHITECTURE.md), [спецификации](docs/SPECS.md), [ADR](docs/adr/).

## Быстрый старт

### Требования

- Windows 10/11 для штатных `.bat` и `.vbs` сценариев;
- актуальный stable Rust через [rustup](https://rustup.rs/);
- локальный LLM-сервер и модель — только для сентимента, не для базового запуска.

### Запуск

```bat
git clone https://github.com/joooo-chan/Trader.git
cd Trader

copy config\trader.example.toml config\trader.toml
cargo test --workspace --locked
cargo run --release -p traderd -- run --config config\trader.toml
```

Дашборд по умолчанию: **http://127.0.0.1:8080**.

Для Windows также доступны `run.bat` и `build.bat`. Проверьте `config/trader.toml` перед запуском: пример конфигурации использует testnet и оставляет `[exec] enabled = false`.

### Локальная LLM (опционально)

`tools/fast_download.py` скачивает GGUF-модель в `models/`. Бинарник `llama-server` не хранится в репозитории: установите его отдельно в `runtime/llama/`, затем включите `[llm]` в конфигурации. Загрузка модели занимает около 10 ГБ.

## Секреты и реальные деньги

1. Создайте локальный файл секретов:

   ```bat
   copy config\secrets.example.toml config\secrets.toml
   ```

2. Используйте **только agent wallet без права вывода**. Никогда не публикуйте приватный ключ.
3. Не включайте `[exec]` для mainnet без независимой проверки и явного намерения принять риск потери средств.
4. `config/secrets.toml`, `config/trader.toml`, базы, логи и модели исключены через `.gitignore`.

См. [SECURITY](SECURITY.md) и [mainnet runbook](docs/RUNBOOK-MAINNET.md).

## Проверка

```bat
cargo test --workspace --locked
python -m unittest discover -s tools -p "test_ab_sentiment.py" -v
```

На момент публикации пройдено **86 unit-тестов** Rust. Дополнительные проверки классификатора и prompt-инъекций описаны в [TESTING](docs/TESTING.md).

## Документация

- [Дорожная карта](docs/ROADMAP.md)
- [Операционный контур](docs/OPERATIONS.md)
- [Безопасность](docs/SECURITY.md)
- [История изменений](CHANGELOG.md)
- [Исследования и наработки](наработки/)
- [Правила участия](CONTRIBUTING.md)

## Лицензия

Открытый код под лицензией [MIT](LICENSE).
