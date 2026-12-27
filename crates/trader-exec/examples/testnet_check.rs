//! Живая проверка тестнета Hyperliquid без средств: подключение по ключу,
//! чтение состояния, подпись действия (dead man's switch). Ордера не ставит.
//! Запуск: cargo run --release -p trader-exec --example testnet_check

use hyperliquid_rust_sdk::{BaseUrl, ExchangeClient, ExchangeResponseStatus, InfoClient};
use alloy::signers::local::PrivateKeySigner;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let raw = std::fs::read_to_string("config/secrets.toml")?;
    let secrets: toml::Value = toml::from_str(&raw)?;
    let key = secrets["hl_private_key"].as_str().expect("hl_private_key");
    let wallet: PrivateKeySigner = key.trim().parse()?;
    let address = wallet.address();
    println!("адрес: {address}");

    let info = InfoClient::new(None, Some(BaseUrl::Testnet)).await?;
    let meta = info.meta().await?;
    println!("meta: {} перпов в universe", meta.universe.len());
    let st = info.user_state(address).await?;
    println!("состояние аккаунта: позиций {}, доступно {}", st.asset_positions.len(), st.withdrawable);

    // подпись действия: scheduleCancel (dead man's switch) — средств не требует,
    // доказывает, что EIP-712-подпись принимается биржей
    let client = ExchangeClient::new(None, wallet, Some(BaseUrl::Testnet), None, None).await?;
    let at = (trader_core::now_ts() as u64 + 300) * 1000;
    match client.schedule_cancel(Some(at), None).await? {
        ExchangeResponseStatus::Ok(_) => println!("schedule_cancel: OK — подпись принята биржей"),
        ExchangeResponseStatus::Err(e) => println!("schedule_cancel: отказ биржи: {e}"),
    }
    Ok(())
}
