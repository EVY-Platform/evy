//! Host capabilities, independent of whether a particular kind of work can run here.

use std::cmp::Reverse;
use std::time::Duration;

use frust_connectivity::{Connectivity as Network, Transport};
use serde::{Deserialize, Serialize};
use sysinfo::System;
use tokio::sync::watch;

use crate::config::HostRankSettings;
use crate::config::operational::MemoryProbe;
use crate::record::now_ms;

/// Field order is preference order. Old offers contain only power and memory.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct HostRank {
    pub plugged_in: bool,
    pub enough_memory: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub connectivity: Connectivity,
    #[serde(default, skip_serializing_if = "is_default")]
    pub compute: Compute,
}

/// Local readings behind the rank. Only the rank travels in a peer offer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostRankSample {
    pub rank: HostRank,
    pub measured_at_ms: i64,
    pub power_known: bool,
    pub available_memory_bytes: Option<u64>,
    /// Retain the interface when the rank groups several transports as metered.
    pub network_interface: Option<NetworkInterface>,
    pub cpu_usage_percent: Option<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum NetworkInterface {
    Wifi,
    Ethernet,
    Cellular,
}

impl HostRank {
    /// A lower ID wins when two hosts have the same resources.
    pub(crate) fn key(self, id: &str) -> (Self, Reverse<&str>) {
        (self, Reverse(id))
    }

    /// What peers predating compute and connectivity see in an offer.
    pub(crate) fn legacy(self) -> Self {
        Self {
            plugged_in: self.plugged_in,
            enough_memory: self.enough_memory,
            ..Self::default()
        }
    }
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// Select among eligible hosts. Stable IDs break ties consistently across peers.
pub(crate) fn select_host<'a>(
    candidates: impl IntoIterator<Item = (HostRank, &'a str)>,
) -> Option<&'a str> {
    candidates
        .into_iter()
        .max_by_key(|&(rank, id)| rank.key(id))
        .map(|(_, id)| id)
}

/// The default route's cost and transport. Never send addresses or network identifiers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Connectivity {
    #[default]
    Unknown,
    Metered,
    Wifi,
    Ethernet,
}

impl Connectivity {
    fn current() -> (Self, Option<NetworkInterface>) {
        let Some(path) = Network::current() else {
            return (Self::Unknown, None);
        };
        let link = match path.transport {
            Transport::Wifi => Some(NetworkInterface::Wifi),
            Transport::Ethernet => Some(NetworkInterface::Ethernet),
            Transport::Cellular => Some(NetworkInterface::Cellular),
            _ => None,
        };
        (
            Self::classify(path.transport, path.expensive, path.constrained),
            link,
        )
    }

    fn classify(transport: Transport, expensive: bool, constrained: bool) -> Self {
        if expensive || constrained || transport == Transport::Cellular {
            return Self::Metered;
        }
        match transport {
            Transport::Ethernet => Self::Ethernet,
            Transport::Wifi => Self::Wifi,
            _ => Self::Unknown,
        }
    }
}

/// Estimate idle capacity in whole logical cores. Prefer more total cores, then
/// higher reported frequency when two hosts have the same spare capacity.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Compute {
    pub available_cores: usize,
    pub logical_cores: usize,
    pub frequency_mhz: u64,
}

impl Compute {
    // Keep the startup frequency so clock scaling cannot restart an election.
    fn baseline(cpu: &mut System) -> Self {
        cpu.refresh_cpu_all();
        Self {
            logical_cores: cpu.cpus().len(),
            frequency_mhz: cpu
                .cpus()
                .iter()
                .map(|c| c.frequency())
                .max()
                .unwrap_or_default(),
            ..Self::default()
        }
    }

    fn with_usage(mut self, usage: f32) -> Self {
        let idle = self.logical_cores as f32 * (1.0 - usage.clamp(0.0, 100.0) / 100.0);
        // Ignore sub-core fluctuations at rounding boundaries on multicore hosts.
        if self.logical_cores <= 1 || (idle - self.available_cores as f32).abs() >= 1.0 {
            self.available_cores = idle.round() as usize;
        }
        self
    }
}

/// One sampler per engine. Take a CPU baseline before measuring utilisation.
pub(crate) async fn monitor(settings: HostRankSettings, tx: watch::Sender<Option<HostRankSample>>) {
    // Start monitoring before the first CPU sample so the route has time to arrive.
    let _ = Network::current();
    let mut cpu = System::new().ok();
    let mut compute = cpu.as_mut().map(Compute::baseline).unwrap_or_default();
    tokio::time::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL).await;
    let mut was_enough = false;
    loop {
        let usage = cpu.as_mut().map(|cpu| {
            cpu.refresh_cpu_usage();
            cpu.global_cpu_usage()
        });
        if let Some(usage) = usage {
            compute = compute.with_usage(usage);
        }
        let sample = measure(&settings, was_enough, compute, usage).await;
        was_enough = sample.rank.enough_memory;
        if tx.send(Some(sample)).is_err() {
            return;
        }
        tokio::time::sleep(settings.rank_refresh).await;
    }
}

async fn measure(
    settings: &HostRankSettings,
    was_enough: bool,
    compute: Compute,
    usage: Option<f32>,
) -> HostRankSample {
    let power = &settings.power_probe;
    let memory = &settings.memory_probe;
    let (battery, stats) = tokio::join!(
        probe(&power.program, &power.args, settings.probe_timeout),
        probe(&memory.program, &memory.args, settings.probe_timeout)
    );
    let available = stats
        .as_deref()
        .and_then(|stats| available_memory(stats, memory));
    let (connectivity, network_interface) = Connectivity::current();
    HostRankSample {
        network_interface,
        measured_at_ms: now_ms(),
        power_known: battery.is_some(),
        available_memory_bytes: available,
        cpu_usage_percent: usage.map(|percent| percent.round() as u8),
        rank: HostRank {
            connectivity,
            compute,
            plugged_in: battery.is_some_and(|line| line.contains(power.plugged_in_marker.as_str())),
            enough_memory: enough_memory(settings, available, was_enough),
        },
    }
}

/// A host keeps its preference until memory falls below the low level, so a reading near a
/// single limit cannot flip the rank and restart the election.
fn enough_memory(settings: &HostRankSettings, available: Option<u64>, was_enough: bool) -> bool {
    let needed = if was_enough {
        settings.low_memory_bytes
    } else {
        settings.enough_memory_bytes
    };
    available.is_some_and(|bytes| bytes >= needed)
}

async fn probe(command: &str, args: &[String], timeout: Duration) -> Option<String> {
    let output = tokio::time::timeout(
        timeout,
        tokio::process::Command::new(command)
            .args(args)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn available_memory(stats: &str, probe: &MemoryProbe) -> Option<u64> {
    let mut lines = stats.lines();
    let page_size: u64 = lines
        .next()?
        .split(probe.page_size_marker.as_str())
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = lines
        .filter_map(|line| {
            let (label, value) = line.split_once(':')?;
            probe
                .available_labels
                .iter()
                .any(|wanted| wanted == label)
                .then(|| value.trim().trim_end_matches('.').parse::<u64>().ok())
                .flatten()
        })
        .sum::<u64>();
    Some(pages.saturating_mul(page_size))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::LazyLock;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        hosts: [String; 3],
        memory: Memory,
        cpu: Cpu,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Memory {
        enough_bytes: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Cpu {
        cores: usize,
        usage: f32,
        nearby_usage: f32,
        available: usize,
        frequency_mhz: u64,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/host/host_rank.json")).unwrap()
    });

    #[test]
    fn rank_compares_power_memory_network_then_spare_compute_before_id() {
        let [a, b, c] = FX.hosts.each_ref().map(String::as_str);
        let cpu = &FX.cpu;
        let idle = Compute {
            logical_cores: cpu.cores,
            available_cores: cpu.cores,
            frequency_mhz: cpu.frequency_mhz,
        };
        let busy = idle.with_usage(cpu.usage);
        assert_eq!(busy.available_cores, cpu.available);
        assert_eq!(busy.with_usage(cpu.nearby_usage), busy);
        assert!(
            busy > Compute {
                logical_cores: cpu.cores - 1,
                ..busy
            }
        );
        assert!(
            busy > Compute {
                frequency_mhz: cpu.frequency_mhz - 1,
                ..busy
            }
        );
        let battery = HostRank {
            compute: idle,
            connectivity: Connectivity::Ethernet,
            enough_memory: true,
            ..Default::default()
        };
        let powered = HostRank {
            plugged_in: true,
            ..Default::default()
        };
        assert!(powered > battery);
        let rank = HostRank {
            plugged_in: true,
            ..battery
        };
        let metered = HostRank {
            connectivity: Connectivity::Metered,
            ..rank
        };
        // Memory outranks the network and compute.
        assert!(
            HostRank {
                enough_memory: true,
                ..powered
            } > HostRank {
                enough_memory: false,
                ..rank
            }
        );
        let wifi = HostRank {
            connectivity: Connectivity::Wifi,
            compute: busy,
            ..rank
        };
        assert!(wifi > metered);
        assert!(
            metered
                > HostRank {
                    connectivity: Connectivity::Unknown,
                    ..metered
                }
        );
        let faster = HostRank {
            compute: idle,
            ..wifi
        };
        assert_eq!(select_host([(wifi, a), (faster, c), (faster, b)]), Some(b));
    }

    #[test]
    fn hotspot_and_low_data_mode_override_the_interface() {
        use Connectivity::*;
        assert_eq!(Connectivity::classify(Transport::Wifi, false, false), Wifi);
        assert_eq!(
            Connectivity::classify(Transport::Ethernet, false, false),
            Ethernet
        );
        assert_eq!(
            Connectivity::classify(Transport::Other, false, false),
            Unknown
        );
        assert_eq!(
            Connectivity::classify(Transport::Cellular, false, false),
            Metered
        );
        assert_eq!(
            Connectivity::classify(Transport::Wifi, true, false),
            Metered
        );
        assert_eq!(
            Connectivity::classify(Transport::Wifi, false, true),
            Metered
        );
    }

    /// A host gains its preference at the enough level and keeps it down to the derived lower
    /// level, so a reading near a single limit cannot flip the rank and restart the election.
    #[test]
    fn a_memory_reading_near_the_limit_does_not_flip_the_rank() {
        let m = &FX.memory;
        let settings = crate::config::Settings::defaults_with(|o| {
            o.limits.host_rank.enough_memory_bytes = m.enough_bytes
        })
        .unwrap();
        let s = &settings.engine().host_rank;
        // Gaining the preference: exactly at the enough level, not one byte below.
        assert!(enough_memory(s, Some(m.enough_bytes), false));
        assert!(!enough_memory(s, Some(m.enough_bytes - 1), false));
        // Keeping it: exactly at the lower level, lost one byte below.
        assert!(enough_memory(s, Some(m.enough_bytes - 1), true));
        assert!(enough_memory(s, Some(s.low_memory_bytes), true));
        assert!(!enough_memory(s, Some(s.low_memory_bytes - 1), true));
        assert!(!enough_memory(s, None, true));
    }
}
