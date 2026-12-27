// addr_check: выводит адрес кошелька из приватного ключа (проверка перед депозитом).
use alloy::signers::local::PrivateKeySigner;

fn main() {
    let key = std::env::args().nth(1).expect("usage: addr_check <hex-key>");
    let w: PrivateKeySigner = key.parse().expect("невалидный ключ");
    println!("{}", w.address());
}
