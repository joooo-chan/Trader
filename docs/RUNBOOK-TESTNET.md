# Запуск на Hyperliquid testnet

> Цель testnet — проверить подписи, ордера, перезапуски и reconciliation без риска реальными средствами. Ликвидность и поведение testnet могут отличаться от mainnet.

## 1. Подготовьте конфигурацию

```bat
copy config\trader.example.toml config\trader.toml
copy config\secrets.example.toml config\secrets.toml
```

В `config/trader.toml` установите:

```toml
[market]
testnet = true

[exec]
enabled = false
testnet = true
```

Сначала оставьте `exec.enabled = false` и проверьте, что сбор данных и дашборд работают.

## 2. Используйте отдельный agent wallet

- Создайте отдельный кошелёк для бота, не используйте основной.
- Agent wallet должен иметь право торговать, но не выводить средства.
- Впишите его приватный ключ только в локальный `config/secrets.toml`:

```toml
hl_private_key = "0x<64 hex символа>"
```

Файл исключён через `.gitignore`. Не передавайте ключ в командной строке, issue, логах или скриншотах.

## 3. Получите тестовые средства

Используйте официальный интерфейс Hyperliquid testnet и актуальную инструкцию faucet. Условия получения тестовых средств могут меняться; не отправляйте реальные деньги непроверенным сервисам.

## 4. Соберите и проверьте

```bat
cargo test --workspace --locked
cargo build --release
```

Запустите систему:

```bat
target\release\traderd.exe run --config config\trader.toml
```

Проверьте дашборд и `/api/health`, затем включите `[exec] enabled = true` только если готовы размещать тестовые ордера.

## 5. Приёмочные сценарии

- Открытие и закрытие тестовой позиции.
- Частичное исполнение и отмена ордера.
- Повтор после таймаута без дубликата `cloid`.
- Перезапуск с восстановлением состояния из SQLite и биржи.
- Kill-switch останавливает новые входы.
- Срабатывание reduce-only стопа.
- Отсутствие рассинхронизации позиций и ордеров.

Не переходите к mainnet при незакрытых ошибках reconciliation. Реальный запуск описан в [RUNBOOK-MAINNET](RUNBOOK-MAINNET.md).
