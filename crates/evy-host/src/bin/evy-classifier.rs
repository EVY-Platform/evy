//! The permission classifier as a program of its own, which EVY starts and ends: a native library that
//! hangs or crashes ends with it. `evy-classifier <library>` loads the packaged models with the native
//! library at that path. One JSON line then says whether they passed their checks, and each JSON line in,
//! a projected operation, gets one out. It ends when its input closes.

use std::path::Path;

use anyhow::{Context as _, Result};

fn main() -> Result<()> {
    let library = std::env::args_os()
        .nth(1)
        .context("usage: evy-classifier <library>")?;
    let (input, output) = (std::io::stdin().lock(), std::io::stdout().lock());
    evy_host::engine::classifier_program(Path::new(&library), input, output)?;
    Ok(())
}
