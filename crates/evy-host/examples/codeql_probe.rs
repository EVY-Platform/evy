//! Deliberately vulnerable code: a probe of what `CodeQL` flags in Rust. Never merge or run it.
//!
//! Every function takes its tainted value from a remote response, as the scan's threat model
//! only counts remote sources. The comment on each names the query it should trigger.

use anyhow::{Context, Result};
use rusqlite::Connection;
use sha2::{Digest, Sha256};

/// The address is an argument: the constant policy keeps endpoints out of the source.
fn remote() -> Result<String> {
    std::env::args().nth(1).context("usage: codeql_probe <url>")
}

async fn remote_text() -> Result<String> {
    Ok(reqwest::get(remote()?).await?.text().await?)
}

/// rust/sql-injection
async fn sql_injection(connection: &Connection) -> Result<usize> {
    let name = remote_text().await?;
    let query = format!("DELETE FROM users WHERE name = '{name}'");
    Ok(connection.execute(&query, [])?)
}

/// rust/path-injection
async fn path_injection() -> Result<String> {
    let name = remote_text().await?;
    Ok(std::fs::read_to_string(format!("/var/data/{name}"))?)
}

/// rust/request-forgery
async fn request_forgery() -> Result<String> {
    let url = remote_text().await?;
    Ok(reqwest::get(url).await?.text().await?)
}

/// rust/uncontrolled-allocation-size
async fn uncontrolled_allocation() -> Result<Vec<u8>> {
    let size: usize = remote_text().await?.trim().parse()?;
    Ok(Vec::with_capacity(size))
}

/// rust/log-injection
async fn log_injection() -> Result<()> {
    let user = remote_text().await?;
    println!("login attempt by {user}");
    Ok(())
}

/// rust/cleartext-logging
fn cleartext_logging(password: &str) {
    println!("the password is {password}");
}

/// rust/cleartext-transmission
async fn cleartext_transmission(password: &str) -> Result<String> {
    let url = format!("{}?password={password}", remote()?);
    Ok(reqwest::get(url).await?.text().await?)
}

/// rust/cleartext-storage-database
fn cleartext_storage(connection: &Connection, password: &str) -> Result<usize> {
    let query = format!("INSERT INTO users (password) VALUES ('{password}')");
    Ok(connection.execute(&query, [])?)
}

/// rust/weak-sensitive-data-hashing
fn weak_password_hash(password: &str) -> Vec<u8> {
    Sha256::digest(password.as_bytes()).to_vec()
}

/// rust/disabled-certificate-check
async fn disabled_certificate_check() -> Result<String> {
    let client = reqwest::Client::builder()
        .danger_accept_invalid_certs(true)
        .build()?;
    Ok(client.get(remote()?).send().await?.text().await?)
}

#[tokio::main]
async fn main() -> Result<()> {
    let connection = Connection::open("users.db")?;
    let password = "hunter2";
    println!("{}", sql_injection(&connection).await?);
    println!("{}", path_injection().await?);
    println!("{}", request_forgery().await?);
    println!("{}", uncontrolled_allocation().await?.capacity());
    log_injection().await?;
    cleartext_logging(password);
    println!("{}", cleartext_transmission(password).await?);
    println!("{}", cleartext_storage(&connection, password)?);
    println!("{}", weak_password_hash(password).len());
    println!("{}", disabled_certificate_check().await?);
    Ok(())
}
