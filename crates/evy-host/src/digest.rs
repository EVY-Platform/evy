//! SHA-256 as lowercase hex. Stored digests depend on this exact form.

use data_encoding::HEXLOWER;
use sha2::{Digest as _, Sha256};

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    HEXLOWER.encode(&Sha256::digest(bytes))
}

/// [`sha256_hex`] of what `reader` holds, read to its end, and how many bytes that was.
pub(crate) fn sha256_hex_read(mut reader: impl std::io::Read) -> std::io::Result<(String, u64)> {
    struct Hashing(Sha256);
    impl std::io::Write for Hashing {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.update(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut hasher = Hashing(Sha256::new());
    let read = std::io::copy(&mut reader, &mut hasher)?;
    Ok((HEXLOWER.encode(&hasher.0.finalize()), read))
}
