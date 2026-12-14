//! Host capabilities, independent of whether a particular kind of work can run here.

use std::cmp::Reverse;
use std::path::Path;
use std::time::Duration;

use frust_connectivity::{Connectivity as Network, Transport};
use serde::{Deserialize, Serialize};
use sysinfo::System;
use tokio::sync::watch;

use crate::config::HostRankSettings;
use crate::config::operational::{ConnectivityProbe, MemoryProbe, PowerProbe};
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
    fn read(probe: &ConnectivityProbe) -> (Self, Option<NetworkInterface>) {
        match probe {
            ConnectivityProbe::System {} => Self::current(),
            ConnectivityProbe::DefaultRoute {
                routes,
                interfaces,
                up_flag,
                reject_flag,
            } => read_default_route(
                Path::new(routes),
                Path::new(interfaces),
                *up_flag,
                *reject_flag,
            ),
        }
    }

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
///
/// CPU history and the `system` memory probe share one [`System`]: a second one would have no
/// usage delta, and would report no memory until refreshed.
pub(crate) async fn monitor(settings: HostRankSettings, tx: watch::Sender<Option<HostRankSample>>) {
    // The system probe's first sample is early; start it now so the route can arrive before the
    // CPU baseline is done. A route-table probe reads the file when the sample is taken.
    if matches!(&settings.connectivity_probe, ConnectivityProbe::System {}) {
        let _ = Network::current();
    }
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
        let sample = measure(&settings, was_enough, compute, usage, cpu.as_mut()).await;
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
    system: Option<&mut System>,
) -> HostRankSample {
    // Command probes stay concurrent, as they were when both were always commands.
    let (power, available) = tokio::join!(
        settings.power_probe.read(settings.probe_timeout),
        settings.memory_probe.read(settings.probe_timeout, system),
    );
    let (connectivity, network_interface) = Connectivity::read(&settings.connectivity_probe);
    HostRankSample {
        network_interface,
        measured_at_ms: now_ms(),
        power_known: power.is_some(),
        available_memory_bytes: available,
        cpu_usage_percent: usage.map(|percent| percent.round() as u8),
        rank: HostRank {
            connectivity,
            compute,
            plugged_in: power.unwrap_or(false),
            enough_memory: enough_memory(settings, available, was_enough),
        },
    }
}

impl PowerProbe {
    /// `None` is an unknown reading. A command that runs and does not show the plugged-in
    /// marker is unplugged, and known.
    async fn read(&self, timeout: Duration) -> Option<bool> {
        match self {
            PowerProbe::Command {
                program,
                args,
                plugged_in_marker,
            } => {
                let line = probe(program, args, timeout).await?;
                Some(line.contains(plugged_in_marker.as_str()))
            }
            PowerProbe::PowerSupply { root } => read_power_supply(Path::new(root)),
        }
    }
}

impl MemoryProbe {
    async fn read(&self, timeout: Duration, system: Option<&mut System>) -> Option<u64> {
        match self {
            MemoryProbe::Command {
                program,
                args,
                page_size_marker,
                available_labels,
            } => {
                let stats = probe(program, args, timeout).await?;
                available_memory(&stats, page_size_marker, available_labels)
            }
            MemoryProbe::System {} => system.and_then(system_memory),
        }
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

fn available_memory(
    stats: &str,
    page_size_marker: &str,
    available_labels: &[String],
) -> Option<u64> {
    let mut lines = stats.lines();
    let page_size: u64 = lines
        .next()?
        .split(page_size_marker)
        .nth(1)?
        .split_whitespace()
        .next()?
        .parse()
        .ok()?;
    let pages = lines
        .filter_map(|line| {
            let (label, value) = line.split_once(':')?;
            available_labels
                .iter()
                .any(|wanted| wanted == label)
                .then(|| value.trim().trim_end_matches('.').parse::<u64>().ok())
                .flatten()
        })
        .sum::<u64>();
    Some(pages.saturating_mul(page_size))
}

/// Available bytes from the monitor's [`System`], refreshed in place.
fn system_memory(system: &mut System) -> Option<u64> {
    system.refresh_memory();
    known_memory(system.available_memory())
}

/// Zero stays unknown: a [`System`] starts empty, and a failed refresh leaves that zero.
fn known_memory(bytes: u64) -> Option<u64> {
    (bytes > 0).then_some(bytes)
}

/// Mains state from a sysfs `power_supply` class. `None` is an unreadable root.
///
/// Plugged in when any supply other than a battery is online (`1`, or `2` for programmable
/// power such as USB-C PD), or when no supply is a system
/// battery. A battery whose `scope` is `Device` is a peripheral (a mouse, a keyboard). A class
/// with no supplies is a desktop: plugged in, and known.
fn read_power_supply(root: &Path) -> Option<bool> {
    let Ok(entries) = std::fs::read_dir(root) else {
        return None;
    };
    let mut system_battery = false;
    let mut external_online = false;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let Some(kind) = sysfs_line(&path.join("type")) else {
            continue;
        };
        if kind == "Battery" {
            if sysfs_line(&path.join("scope")).as_deref() != Some("Device") {
                system_battery = true;
            }
        } else if matches!(sysfs_line(&path.join("online")).as_deref(), Some("1" | "2")) {
            external_online = true;
        }
    }
    Some(external_online || !system_battery)
}

fn sysfs_line(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|text| text.trim().to_owned())
}

/// Interface of the default route: the up, non-reject route with a `00000000` destination and
/// mask and the lowest metric. A VPN's `0.0.0.0/1` half shares the destination but is not a
/// default route, and an unreachable or prohibit default is no connection at all.
///
/// A `wireless` directory under that interface is Wi-Fi; any other interface is Ethernet. No
/// default route, an interface missing from `interfaces`, or a table that cannot be read is
/// [`Connectivity::Unknown`]. The table has no expensive or constrained flag, so this reading is
/// never [`Connectivity::Metered`].
fn read_default_route(
    routes: &Path,
    interfaces: &Path,
    up_flag: u32,
    reject_flag: u32,
) -> (Connectivity, Option<NetworkInterface>) {
    let Ok(table) = std::fs::read_to_string(routes) else {
        return (Connectivity::Unknown, None);
    };
    let Some(iface) = default_interface(&table, up_flag, reject_flag) else {
        return (Connectivity::Unknown, None);
    };
    let interface = interfaces.join(&iface);
    if !interface.is_dir() {
        return (Connectivity::Unknown, None);
    }
    if interface.join("wireless").is_dir() {
        (Connectivity::Wifi, Some(NetworkInterface::Wifi))
    } else {
        (Connectivity::Ethernet, Some(NetworkInterface::Ethernet))
    }
}

fn default_interface(table: &str, up_flag: u32, reject_flag: u32) -> Option<String> {
    let mut lines = table.lines().filter(|line| !line.trim().is_empty());
    let columns: Vec<&str> = lines.next()?.split_whitespace().collect();
    let iface_at = columns.iter().position(|column| *column == "Iface")?;
    let dest_at = columns.iter().position(|column| *column == "Destination")?;
    let metric_at = columns.iter().position(|column| *column == "Metric")?;
    let mask_at = columns.iter().position(|column| *column == "Mask")?;
    let flags_at = columns.iter().position(|column| *column == "Flags")?;
    let mut best: Option<(u64, String)> = None;
    for line in lines {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (Some(dest), Some(mask), Some(flags), Some(metric_text), Some(iface)) = (
            fields.get(dest_at).copied(),
            fields.get(mask_at).copied(),
            fields.get(flags_at).copied(),
            fields.get(metric_at).copied(),
            fields.get(iface_at).copied(),
        ) else {
            continue;
        };
        let usable = u32::from_str_radix(flags, 16)
            .is_ok_and(|flags| flags & up_flag != 0 && flags & reject_flag == 0);
        if dest != "00000000" || mask != "00000000" || !usable {
            continue;
        }
        let Ok(metric) = metric_text.parse::<u64>() else {
            continue;
        };
        if best
            .as_ref()
            .is_none_or(|(best_metric, _)| metric < *best_metric)
        {
            best = Some((metric, iface.to_owned()));
        }
    }
    best.map(|(_, iface)| iface)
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
        power: Vec<PowerCase>,
        routes: Vec<RouteCase>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Memory {
        enough_bytes: u64,
        /// A `sysinfo` reading of zero: the host's memory is unknown.
        unknown_bytes: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PowerCase {
        name: String,
        unreadable: bool,
        supplies: Vec<Supply>,
        plugged_in: bool,
        power_known: bool,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Supply {
        name: String,
        files: std::collections::BTreeMap<String, String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct RouteCase {
        name: String,
        /// A `/proc/net/route` sample: header, then whitespace-separated rows.
        table: String,
        /// Directories under the interfaces root; `wireless` ones also get a `wireless` directory.
        interfaces: Vec<String>,
        wireless: Vec<String>,
        connectivity: Connectivity,
        interface: Option<NetworkInterface>,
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

    #[test]
    fn each_os_resolves_its_own_host_rank_probes() {
        use crate::config::{Os, Settings};
        let probes = &crate::config::defaults::HOST.host_rank;
        for os in Os::ALL {
            let settings = Settings::defaults_for(os);
            let rank = &settings.engine().host_rank;
            assert_eq!(&rank.power_probe, probes.power_probe.get(os));
            assert_eq!(&rank.memory_probe, probes.memory_probe.get(os));
            assert_eq!(&rank.connectivity_probe, probes.connectivity_probe.get(os));
        }
    }

    #[test]
    fn linux_power_supplies_distinguish_mains_batteries_and_an_unreadable_root() {
        let root = tempfile::tempdir().unwrap();
        for case in &FX.power {
            let path = root.path().join(&case.name);
            if !case.unreadable {
                std::fs::create_dir_all(&path).unwrap();
                for supply in &case.supplies {
                    let dir = path.join(&supply.name);
                    std::fs::create_dir(&dir).unwrap();
                    for (file, contents) in &supply.files {
                        std::fs::write(dir.join(file), contents).unwrap();
                    }
                }
            }
            let reading = read_power_supply(&path);
            assert_eq!(
                reading,
                case.power_known.then_some(case.plugged_in),
                "{}",
                case.name
            );
        }
    }

    #[test]
    fn linux_default_route_uses_the_lowest_metric_and_the_wireless_directory() {
        let settings = crate::config::Settings::defaults_for(crate::config::Os::Linux);
        let ConnectivityProbe::DefaultRoute {
            up_flag,
            reject_flag,
            ..
        } = settings.engine().host_rank.connectivity_probe
        else {
            panic!("the packaged Linux connectivity probe reads the default route");
        };
        for case in &FX.routes {
            let dir = tempfile::tempdir().unwrap();
            let routes = dir.path().join("route");
            std::fs::write(&routes, &case.table).unwrap();
            let interfaces = dir.path().join("net");
            std::fs::create_dir(&interfaces).unwrap();
            for iface in &case.interfaces {
                std::fs::create_dir(interfaces.join(iface)).unwrap();
            }
            for iface in &case.wireless {
                std::fs::create_dir(interfaces.join(iface).join("wireless")).unwrap();
            }
            let (connectivity, interface) =
                read_default_route(&routes, &interfaces, up_flag, reject_flag);
            assert_eq!(connectivity, case.connectivity, "{}", case.name);
            assert_eq!(interface, case.interface, "{}", case.name);
        }
    }

    /// Zero is unknown, including a `System` that has not been refreshed yet. Later samples
    /// refresh that same `System` instead of allocating another.
    #[test]
    fn system_memory_treats_zero_as_unknown_and_reuses_one_system() {
        assert_eq!(known_memory(FX.memory.unknown_bytes), None);
        let mut system = System::new().unwrap();
        assert_eq!(system.available_memory(), FX.memory.unknown_bytes);
        let first = system_memory(&mut system).unwrap();
        let second = system_memory(&mut system).unwrap();
        assert!(first > FX.memory.unknown_bytes);
        assert!(second > FX.memory.unknown_bytes);
    }
}
