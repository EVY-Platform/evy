//! The host log: its lines and the sink every part writes them to.

use std::fmt;

use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use crate::channel;
use crate::fresh::now_ms;

evy_contracts::wire_enum! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub enum LogLevel {
        Debug => "debug",
        Info => "info",
        Warn => "warn",
        Error => "error",
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub ts_ms: i64,
    pub level: LogLevel,
    /// A [`Component`](crate::config::Component)'s name or a runtime's.
    pub source: String,
    pub message: String,
}

impl LogLine {
    pub fn new(level: LogLevel, source: impl Into<String>, message: impl Into<String>) -> Self {
        LogLine {
            ts_ms: now_ms(),
            level,
            source: source.into(),
            message: message.into(),
        }
    }
}

impl fmt::Display for LogLine {
    /// `2026-12-11T09:30:05.042Z info  engine: message` (the `logs/host.log` line format).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} {:<5} {}: {}",
            evy_contracts::utc::format_utc_ms(self.ts_ms),
            self.level.as_str(),
            self.source,
            self.message
        )
    }
}

/// Cloneable sender of [`LogLine`]s. The engine drains the receiving end into `logs/host.log` and
/// `Event::Log`. Sending never blocks and never fails (lines are dropped if nobody listens).
#[derive(Clone, Default)]
pub struct LogSink {
    target: LogTarget,
}

#[derive(Clone, Default)]
enum LogTarget {
    #[default]
    Discard,
    Channel(mpsc::UnboundedSender<LogLine>),
    Stderr,
}

impl LogSink {
    pub fn new(tx: mpsc::UnboundedSender<LogLine>) -> Self {
        LogSink {
            target: LogTarget::Channel(tx),
        }
    }

    pub fn channel() -> (Self, mpsc::UnboundedReceiver<LogLine>) {
        let (tx, rx) = mpsc::unbounded_channel();
        (LogSink::new(tx), rx)
    }

    pub fn discard() -> Self {
        LogSink {
            target: LogTarget::Discard,
        }
    }

    pub fn stderr() -> Self {
        LogSink {
            target: LogTarget::Stderr,
        }
    }

    pub fn send(&self, line: LogLine) {
        match &self.target {
            LogTarget::Discard => {}
            LogTarget::Channel(tx) => {
                channel::tell(tx, line);
            }
            LogTarget::Stderr => eprintln!("{line}"),
        }
    }

    pub fn log(&self, level: LogLevel, source: impl Into<String>, message: impl Into<String>) {
        if !matches!(self.target, LogTarget::Discard) {
            self.send(LogLine::new(level, source, message));
        }
    }

    pub fn debug(&self, source: impl Into<String>, message: impl Into<String>) {
        self.log(LogLevel::Debug, source, message);
    }

    pub fn info(&self, source: impl Into<String>, message: impl Into<String>) {
        self.log(LogLevel::Info, source, message);
    }

    pub fn warn(&self, source: impl Into<String>, message: impl Into<String>) {
        self.log(LogLevel::Warn, source, message);
    }

    pub fn error(&self, source: impl Into<String>, message: impl Into<String>) {
        self.log(LogLevel::Error, source, message);
    }
}

impl fmt::Debug for LogSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let target = match self.target {
            LogTarget::Discard => "discard",
            LogTarget::Channel(_) => "channel",
            LogTarget::Stderr => "stderr",
        };
        write!(f, "LogSink({target})")
    }
}
