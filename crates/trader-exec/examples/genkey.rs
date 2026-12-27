//! Генерация ключа аккаунта Hyperliquid (этапы 3–4).
//! Запуск: cargo run --release -p trader-exec --example genkey
//! Печатает адрес (публичный) и приватный ключ (секрет — хранить в
//! config/secrets.toml, права только владельца, в git не попадает).

use alloy::signers::local::PrivateKeySigner;

fn main() {
    let signer = PrivateKeySigner::random();
    println!("address={}", signer.address());
    println!("private_key=0x{}", alloy::primitives::hex::encode(signer.to_bytes()));
}
