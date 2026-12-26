//! What two hosts say to each other in a session, and how it is written on the stream.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use evy_contracts::SYNC;
use evy_contracts::record::Record;
use iroh::endpoint::{ReadExactError, RecvStream, SendStream};
use serde::{Deserialize, Serialize};

use crate::host_rank::HostRank;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerOffer {
    /// Since when its host could run schedules. No host reads another's: each uses its own.
    pub open_since_ms: i64,
    /// Only hosts that can currently dispatch advertise a rank.
    pub rank: Option<HostRank>,
    pub selected_host: Option<String>,
    /// Changes when this host's availability or choice changes. Peers echo the offer they saw.
    pub generation: String,
    pub seen: BTreeMap<String, String>,
}

/// On the wire: a `u32` big-endian length and JSON, at most `evy_contracts::SYNC.max_frame_bytes`.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub(super) enum Frame {
    Hello {
        host: String,
        name: String,
        cursors: BTreeMap<String, u64>,
    },
    Record(Record),
    Scheduler(SchedulerOffer),
}

fn encode_frame(frame: &Frame) -> Result<Vec<u8>> {
    let prefix = SYNC.length_prefix_bytes;
    let mut buf = vec![0u8; prefix];
    serde_json::to_writer(&mut buf, frame)?;
    let len = buf.len() - prefix;
    if len > SYNC.max_frame_bytes {
        bail!(
            "frame too large ({len} bytes; the limit is {})",
            SYNC.max_frame_bytes
        );
    }
    buf[..prefix].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(buf)
}

pub(super) async fn write_frame(send: &mut SendStream, frame: &Frame) -> Result<()> {
    send.write_all(&encode_frame(frame)?).await?;
    Ok(())
}

/// `None` on a clean end of stream.
pub(super) async fn read_frame(recv: &mut RecvStream) -> Result<Option<Frame>> {
    let mut len = [0u8; size_of::<u32>()];
    match recv.read_exact(&mut len).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > SYNC.max_frame_bytes {
        bail!(
            "frame too large ({len} bytes; the limit is {})",
            SYNC.max_frame_bytes
        );
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(Some(
        serde_json::from_slice(&buf).context("malformed sync frame")?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_starts_with_its_length_as_four_big_endian_bytes() {
        let bytes = encode_frame(&Frame::Scheduler(SchedulerOffer::default())).unwrap();
        let (prefix, payload) = bytes.split_at(4);
        assert_eq!(prefix, (payload.len() as u32).to_be_bytes());
        assert!(serde_json::from_slice::<Frame>(payload).is_ok());
    }

    #[test]
    fn oversized_frames_are_refused() {
        let frame = Frame::Hello {
            host: "x".repeat(SYNC.max_frame_bytes),
            name: String::new(),
            cursors: BTreeMap::new(),
        };
        let err = encode_frame(&frame).unwrap_err().to_string();
        assert!(err.contains("frame too large"), "{err}");
    }
}
