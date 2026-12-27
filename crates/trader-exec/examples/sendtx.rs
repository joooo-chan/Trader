// sendtx: подписать и отправить одну EVM-транзакцию локальным ключом.
// Применение (07.12): бридж газа ETH mainnet→Arbitrum (LiFi quote) и депозит
// USDC в Hyperliquid (transfer на официальный bridge-контракт).
// usage: sendtx <key> <rpc> <chain_id> <to> <value_wei_hex> <data_hex> [gas_limit]
// Перед отправкой: chain_id сверяется с сетью, стоимость (value+газ) не должна
// превышать баланс. Хеш печатается сразу, дальше ждём receipt.
use alloy::{
    network::{EthereumWallet, TransactionBuilder},
    primitives::{Address, Bytes, U256},
    providers::{Provider, ProviderBuilder},
    rpc::types::TransactionRequest,
    signers::local::PrivateKeySigner,
};
use std::str::FromStr;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    anyhow::ensure!(a.len() >= 7, "usage: sendtx <key> <rpc> <chain_id> <to> <value_wei_hex> <data_hex> [gas_limit]");
    let signer: PrivateKeySigner = a[1].trim().parse()?;
    let from = signer.address();
    let provider = ProviderBuilder::new()
        .wallet(EthereumWallet::from(signer))
        .connect_http(a[2].parse()?);
    let want_chain: u64 = a[3].parse()?;
    let chain = provider.get_chain_id().await?;
    anyhow::ensure!(chain == want_chain, "RPC отдаёт chain_id {chain}, ожидали {want_chain}");
    let to = Address::from_str(&a[4])?;
    let value = U256::from_str_radix(a[5].trim_start_matches("0x"), 16)?;
    let data: Bytes = a[6].parse()?;
    let nonce = provider.get_transaction_count(from).await?;
    let balance = provider.get_balance(from).await?;
    let fees = provider.estimate_eip1559_fees().await?;
    let (max_fee, max_prio) = (fees.max_fee_per_gas, fees.max_priority_fee_per_gas);
    let mut tx = TransactionRequest::default()
        .from(from).to(to).value(value)
        .input(data.into())
        .nonce(nonce).with_chain_id(chain)
        .max_fee_per_gas(max_fee).max_priority_fee_per_gas(max_prio);
    let gas_limit: u64 = if a.len() > 7 {
        u64::from_str_radix(a[7].trim_start_matches("0x"), 16)?
    } else {
        provider.estimate_gas(tx.clone()).await? * 12 / 10 // +20% запас
    };
    tx = tx.gas_limit(gas_limit);
    let total = value + U256::from(gas_limit) * U256::from(max_fee);
    anyhow::ensure!(total <= balance,
        "не хватает: надо {total} wei (value+газ), на адресе {balance}");
    println!("from={from} to={to} value={value} gas_limit={gas_limit} max_fee={max_fee} nonce={nonce}");
    let pending = provider.send_transaction(tx).await?;
    println!("tx_hash={}", pending.tx_hash());
    let receipt = pending.get_receipt().await?;
    println!("status={} block={:?}", receipt.status(), receipt.block_number);
    anyhow::ensure!(receipt.status(), "транзакция отклонена сетью (reverted)");
    Ok(())
}
