//! Prints a new key for `WORKBENCH_SECRET_KEY`: keys typed into Settings are encrypted with it.
//! Keep it somewhere safe; stored keys cannot be read without it.
//!
//! This is the one program that prints directly (the console guard in `tests/secrets.rs` exempts
//! this file by name): a key it has just made is not a stored secret, and showing it once is the
//! whole point.
//!
//! Run: `cargo run -p server --bin generate-secret-key`

fn main() {
    println!("{}", llm::secrets::Vault::generate_key());
}
