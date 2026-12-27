//! What of a tool call's input and output is small enough to keep.

use serde_json::Value;

pub(crate) fn tool_payload(value: Option<Value>, max_bytes: usize) -> Option<Value> {
    let value = value.filter(|value| !value.is_null())?;
    Some(if fits(&value, max_bytes) {
        value
    } else {
        Value::String("Tool payload exceeds the history size limit.".into())
    })
}

/// Whether `value` as JSON is at most `max_bytes`, without writing past the limit.
fn fits(value: &Value, max_bytes: usize) -> bool {
    struct Budget(usize);
    impl std::io::Write for Budget {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = (self.0.checked_sub(bytes.len()))
                .ok_or_else(|| std::io::Error::other("over the limit"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    serde_json::to_writer(Budget(max_bytes), value).is_ok()
}
