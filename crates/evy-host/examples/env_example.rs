//! Prints `.env.example`, which is generated from `config/env.json` and the defaults:
//!
//! `cargo run -p evy-host --example env_example > .env.example`
//!
//! `tests/configuration.rs` fails when the checked-in file differs.

fn main() {
    print!("{}", evy_host::config::env_example());
}
