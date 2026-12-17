//! Parse each field independently. Unsupported or invalid values stay absent.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Default, Serialize, Deserialize)]
pub(crate) struct Sample {
    pub at: i64,
    pub ram_mib: Option<u64>,
    pub ram_used_mib: Option<u64>,
    pub load: Option<f64>,
    pub disk_pct: Option<f64>,
    pub vram_mib: Option<u64>,
    pub vram_used_mib: Option<u64>,
    pub gpu_pct: Option<f64>,
    pub temp_c: Option<f64>,
    pub power_w: Option<f64>,
    pub cpu_pct: Option<f64>,
    pub cpu_temp_c: Option<f64>,
    pub load5: Option<f64>,
    pub load15: Option<f64>,
    pub swap_mib: Option<u64>,
    pub swap_used_mib: Option<u64>,
    pub net_rx_bps: Option<f64>,
    pub net_tx_bps: Option<f64>,
    pub disk_read_bps: Option<f64>,
    pub disk_write_bps: Option<f64>,
    pub uptime_s: Option<u64>,
}

#[derive(Clone, Default, Serialize)]
pub(crate) struct Gpu {
    pub name: String,
    pub vram_mib: Option<u64>,
    pub vram_used_mib: Option<u64>,
    pub gpu_pct: Option<f64>,
    pub temp_c: Option<f64>,
    pub power_w: Option<f64>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Disk {
    pub mount: String,
    pub total_mib: u64,
    pub used_mib: u64,
}

#[derive(Clone, Serialize)]
pub(crate) struct Process {
    pub pid: u64,
    pub name: String,
    pub mem_pct: Option<f64>,
    pub rss_mib: u64,
}

/// Cumulative counters from the previous poll, turned into rates on the next.
#[derive(Clone, Copy, Default)]
pub(crate) struct Counters {
    at: i64,
    cpu: Option<(u64, u64)>,
    net: Option<(u64, u64)>,
    disk: Option<(u64, u64)>,
}

impl Counters {
    pub fn new(at: i64) -> Self {
        Self {
            at,
            ..Default::default()
        }
    }
    /// Fill `sample` with rates against `prev`; counters that went backwards are dropped.
    pub fn rates(&self, prev: &Counters, sample: &mut Sample) {
        let secs = (self.at - prev.at) as f64 / 1000.;
        if !(1. ..=600.).contains(&secs) {
            return;
        }
        let delta = |cur: Option<(u64, u64)>, old: Option<(u64, u64)>| {
            let ((a, b), (c, d)) = (cur?, old?);
            Some((a.checked_sub(c)?, b.checked_sub(d)?))
        };
        if let Some((busy, total)) = delta(self.cpu, prev.cpu).filter(|(_, t)| *t > 0) {
            sample.cpu_pct = Some((1000. * busy as f64 / total as f64).round() / 10.);
        }
        if let Some((rx, tx)) = delta(self.net, prev.net) {
            (sample.net_rx_bps, sample.net_tx_bps) =
                (Some(rx as f64 / secs), Some(tx as f64 / secs));
        }
        if let Some((r, w)) = delta(self.disk, prev.disk) {
            (sample.disk_read_bps, sample.disk_write_bps) =
                (Some(r as f64 / secs), Some(w as f64 / secs));
        }
    }
}

fn virtual_iface(name: &str) -> bool {
    [
        "lo", "veth", "docker", "br-", "virbr", "cni", "flannel", "cali", "vxlan", "utun", "awdl",
        "llw", "bridge", "gif", "stf", "anpi", "ap1",
    ]
    .iter()
    .any(|p| name.starts_with(p))
}

/// Split output of `echo @@name; cat ...` sections.
pub(super) fn sections(s: &str) -> impl Iterator<Item = (&str, &str)> {
    s.split("@@").filter_map(|part| part.split_once('\n'))
}

/// `nproc` then an optional `model name : ...` line (Linux) or brand string then
/// `hw.ncpu` (macOS).
pub(super) fn cpu(s: &str) -> (Option<String>, Option<u64>) {
    let mut cores = None;
    let mut model = None;
    for line in s.lines().map(str::trim).filter(|l| !l.is_empty()) {
        if let Ok(n) = line.parse::<u64>() {
            cores.get_or_insert(n);
        } else {
            let name = line.split_once(':').map_or(line, |(_, v)| v).trim();
            model.get_or_insert_with(|| name.chars().take(96).collect());
        }
    }
    (model, cores)
}

/// `df -Pk` rows for real block devices, skipping read-only system mounts.
pub(super) fn disks(s: &str) -> Vec<Disk> {
    let mut out: Vec<Disk> = vec![];
    for line in s.lines().skip(1) {
        let parts: Vec<_> = line.split_whitespace().collect();
        let [dev, total, used, _, _, mount @ ..] = parts.as_slice() else {
            continue;
        };
        let mount = mount.join(" ");
        let system = mount.starts_with("/System/Volumes/") && mount != "/System/Volumes/Data"
            || mount.starts_with("/snap/")
            || mount.starts_with("/boot");
        let (Ok(total), Ok(used)) = (total.parse::<u64>(), used.parse::<u64>()) else {
            continue;
        };
        if !dev.starts_with("/dev/") || dev.starts_with("/dev/loop") || system || total == 0 {
            continue;
        }
        if out.iter().any(|d| d.mount == mount) || out.len() >= 12 {
            continue;
        }
        out.push(Disk {
            mount: mount.chars().take(160).collect(),
            total_mib: total / 1024,
            used_mib: used / 1024,
        });
    }
    out
}

/// `ps` rows: pid, %mem, rss (KiB), command name.
pub(super) fn processes(s: &str) -> Vec<Process> {
    s.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let pid = parts.next()?.parse().ok()?;
            let mem_pct = parts.next().and_then(pct);
            let rss = parts.next()?.parse::<u64>().ok()?;
            let name = parts.collect::<Vec<_>>().join(" ");
            let name = name.rsplit('/').next().unwrap_or(&name);
            (!name.is_empty()).then(|| Process {
                pid,
                name: name.chars().take(64).collect(),
                mem_pct,
                rss_mib: rss / 1024,
            })
        })
        .take(10)
        .collect()
}

fn number(s: &str) -> Option<f64> {
    s.split_whitespace()
        .next()?
        .parse::<f64>()
        .ok()
        .filter(|x| x.is_finite() && *x >= 0.)
}
fn pct(s: &str) -> Option<f64> {
    number(s.trim().trim_end_matches('%')).filter(|v| *v <= 100.)
}
fn field<'a>(s: &'a str, key: &str) -> Option<&'a str> {
    s.lines()
        .find_map(|line| line.trim().strip_prefix(key).map(str::trim))
}
fn count(s: &str, key: &str) -> Option<u64> {
    field(s, key)?
        .split_whitespace()
        .next()?
        .trim_end_matches('.')
        .parse()
        .ok()
}
pub(super) fn display(s: &str) -> (Option<String>, Option<u64>) {
    (
        field(s, "Chipset Model:").map(|v| v.chars().take(96).collect()),
        count(s, "Total Number of Cores:"),
    )
}
pub(super) fn distro(s: &str) -> Option<String> {
    field(s, "PRETTY_NAME=").map(|v| v.trim_matches('"').chars().take(96).collect())
}
/// `2048.00M`, `20G`, `512K` or plain bytes.
fn size(s: &str) -> Option<u64> {
    let s = s.trim().trim_end_matches('B');
    let (num, unit) = match s.char_indices().last()? {
        (i, c) if c.is_ascii_alphabetic() => (&s[..i], c.to_ascii_uppercase()),
        _ => (s, ' '),
    };
    let mult = match unit {
        ' ' => 1u64,
        'K' => 1 << 10,
        'M' => 1 << 20,
        'G' => 1 << 30,
        'T' => 1 << 40,
        _ => return None,
    };
    Some(
        (num.parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.)?
            * mult as f64) as u64,
    )
}

fn whole_disk(name: &str) -> bool {
    let tail = |prefix: &str| name.strip_prefix(prefix);
    let letters = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase());
    let digits = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
    ["sd", "vd", "xvd", "hd"]
        .iter()
        .any(|p| tail(p).is_some_and(letters))
        || tail("mmcblk").is_some_and(digits)
        || tail("nvme")
            .and_then(|r| r.split_once('n'))
            .is_some_and(|(a, b)| digits(a) && digits(b))
}

pub(super) fn disk(s: &str) -> Option<f64> {
    pct(s
        .lines()
        .find(|l| l.split_whitespace().last() == Some("/"))?
        .split_whitespace()
        .nth(4)?)
}

impl Sample {
    fn loads(&mut self, load: &str) {
        let mut parts = load.split_whitespace().map(number);
        self.load = parts.next().flatten();
        self.load5 = parts.next().flatten();
        self.load15 = parts.next().flatten();
    }
    pub fn linux(&mut self, mem: &str, load: &str) {
        self.loads(load);
        if let Some(total) = count(mem, "MemTotal:") {
            self.ram_mib = Some(total / 1024);
            self.ram_used_mib = count(mem, "MemAvailable:")
                .and_then(|free| total.checked_sub(free))
                .map(|v| v / 1024);
        }
        if let Some(total) = count(mem, "SwapTotal:").filter(|t| *t > 0) {
            self.swap_mib = Some(total / 1024);
            self.swap_used_mib = count(mem, "SwapFree:")
                .and_then(|free| total.checked_sub(free))
                .map(|v| v / 1024);
        }
    }
    /// Sections of `/proc/stat`, `/proc/net/dev`, `/proc/diskstats` and `/proc/uptime`.
    pub fn linux_counters(&mut self, s: &str, counters: &mut Counters) {
        for (name, body) in sections(s) {
            match name.trim() {
                "stat" => {
                    counters.cpu = body.lines().find(|l| l.starts_with("cpu ")).and_then(|l| {
                        let v: Vec<u64> = l
                            .split_whitespace()
                            .skip(1)
                            .take(8)
                            .map(|x| x.parse().ok())
                            .collect::<Option<_>>()?;
                        let total: u64 = v.iter().sum();
                        let idle = v.get(3)? + v.get(4).copied().unwrap_or(0);
                        Some((total.checked_sub(idle)?, total))
                    })
                }
                "net" => {
                    counters.net = body
                        .lines()
                        .filter_map(|l| {
                            let (iface, rest) = l.split_once(':')?;
                            if virtual_iface(iface.trim()) {
                                return None;
                            }
                            let v: Vec<u64> = rest
                                .split_whitespace()
                                .filter_map(|x| x.parse().ok())
                                .collect();
                            Some((*v.first()?, *v.get(8)?))
                        })
                        .try_fold((0u64, 0u64), |(r, t), (a, b)| {
                            Some((r.checked_add(a)?, t.checked_add(b)?))
                        })
                }
                "disk" => {
                    counters.disk = body
                        .lines()
                        .filter_map(|l| {
                            let p: Vec<_> = l.split_whitespace().collect();
                            whole_disk(p.get(2)?).then_some(())?;
                            let read: u64 = p.get(5)?.parse().ok()?;
                            let write: u64 = p.get(9)?.parse().ok()?;
                            Some((read * 512, write * 512))
                        })
                        .try_fold((0u64, 0u64), |(r, w), (a, b)| {
                            Some((r.checked_add(a)?, w.checked_add(b)?))
                        })
                }
                "uptime" => self.uptime_s = number(body).map(|v| v as u64),
                "thermal" => {
                    self.cpu_temp_c = body
                        .lines()
                        .filter_map(|l| l.trim().parse::<f64>().ok())
                        .map(|v| v / 1000.)
                        .filter(|v| *v > 0. && *v < 150.)
                        .reduce(f64::max)
                }
                _ => {}
            }
        }
    }
    /// `top -l 2 -n 0 -s 1`, `netstat -ibn`, `sysctl -n vm.swapusage kern.boottime`.
    pub fn mac_extra(
        &mut self,
        top: &str,
        net: &str,
        sys: &str,
        now: i64,
        counters: &mut Counters,
    ) {
        if let Some(line) = top.lines().rev().find(|l| l.starts_with("CPU usage:")) {
            self.cpu_pct = line
                .split(',')
                .find(|p| p.contains("idle"))
                .and_then(|p| pct(p.split_whitespace().next()?))
                .map(|idle| ((100. - idle) * 10.).round() / 10.);
        }
        counters.disk = top
            .lines()
            .rev()
            .find_map(|l| l.strip_prefix("Disks:"))
            .and_then(|l| {
                let mut sizes = l
                    .split(',')
                    .map(|p| size(p.split_whitespace().next()?.split('/').nth(1)?));
                Some((sizes.next()??, sizes.next()??))
            });
        let mut seen = std::collections::HashSet::new();
        counters.net = net
            .lines()
            .skip(1)
            .filter_map(|l| {
                let p: Vec<_> = l.split_whitespace().collect();
                let name = *p.first()?;
                if virtual_iface(name) || !p.get(2)?.starts_with("<Link#") || !seen.insert(name) {
                    return None;
                }
                let n = p.len();
                Some((
                    p.get(n.checked_sub(5)?)?.parse::<u64>().ok()?,
                    p.get(n - 2)?.parse::<u64>().ok()?,
                ))
            })
            .try_fold((0u64, 0u64), |(r, t), (a, b)| {
                Some((r.checked_add(a)?, t.checked_add(b)?))
            });
        let mb = |key: &str| {
            let v = sys.split(key).nth(1)?.split_whitespace().next()?;
            size(v).map(|b| b >> 20)
        };
        self.swap_mib = mb("total = ").filter(|t| *t > 0);
        self.swap_used_mib = self.swap_mib.and(mb("used = "));
        self.uptime_s = sys
            .split("sec = ")
            .nth(1)
            .and_then(|v| {
                v.split(|c: char| !c.is_ascii_digit())
                    .next()?
                    .parse::<i64>()
                    .ok()
            })
            .and_then(|boot| u64::try_from(now / 1000 - boot).ok());
    }
    pub fn apple_gpu(&mut self, s: &str) {
        self.gpu_pct = s
            .split("\"Device Utilization %\"=")
            .nth(1)
            .and_then(|v| v.split(|c: char| !c.is_ascii_digit()).next())
            .and_then(pct);
    }
    pub fn mac(&mut self, mem: &str, vm: &str, load: &str) {
        self.load = number(load.trim().trim_start_matches('{'));
        let total = mem.trim().parse::<u64>().ok();
        self.ram_mib = total.map(|v| v >> 20);
        self.ram_used_mib = (|| {
            let page = vm
                .split_once("page size of ")?
                .1
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()?;
            let free = count(vm, "Pages free:")?.checked_add(count(vm, "Pages inactive:")?)?;
            Some(total?.checked_sub(free.checked_mul(page)?)? >> 20)
        })();
    }
    pub fn nvidia(&mut self, data: &str) -> Vec<Gpu> {
        let mut cards = vec![];
        for line in data.lines() {
            let parts: Vec<_> = line.split(',').map(str::trim).collect();
            if let [model, total, used, util, temp, power] = parts.as_slice() {
                if total.parse::<u64>().is_err() && pct(util).is_none() {
                    continue;
                }
                cards.push(Gpu {
                    name: model.chars().take(96).collect(),
                    vram_mib: total.parse().ok(),
                    vram_used_mib: used.parse().ok(),
                    gpu_pct: pct(util),
                    temp_c: number(temp),
                    power_w: number(power),
                });
            }
        }
        self.aggregate(&cards);
        cards
    }
    pub fn amd(&mut self, data: &str) -> Vec<Gpu> {
        let Ok(Value::Object(root)) = serde_json::from_str(data) else {
            return vec![];
        };
        let mut cards = vec![];
        for (key, obj) in root {
            if !key.starts_with("card") {
                continue;
            }
            let Some(map) = obj.as_object() else { continue };
            let get = |prefix: &str| {
                map.iter().find_map(|(k, v)| {
                    if !k.starts_with(prefix) {
                        return None;
                    }
                    number(v.as_str().unwrap_or(&v.to_string()))
                })
            };
            cards.push(Gpu {
                name: format!("AMD {key}"),
                vram_mib: get("VRAM Total Memory").map(|v| (v as u64) >> 20),
                vram_used_mib: get("VRAM Total Used Memory").map(|v| (v as u64) >> 20),
                gpu_pct: get("GPU use").filter(|v| *v <= 100.),
                temp_c: get("Temperature (Sensor edge)").or_else(|| get("Temperature")),
                power_w: get("Average Graphics Package Power")
                    .or_else(|| get("Current Socket Graphics Package Power")),
            });
        }
        self.aggregate(&cards);
        cards
    }
    fn aggregate(&mut self, cards: &[Gpu]) {
        if cards.is_empty() {
            return;
        }
        self.vram_mib = cards
            .iter()
            .try_fold(0u64, |n, c| n.checked_add(c.vram_mib?));
        self.vram_used_mib = cards
            .iter()
            .try_fold(0u64, |n, c| n.checked_add(c.vram_used_mib?));
        self.gpu_pct = cards
            .iter()
            .map(|c| c.gpu_pct)
            .sum::<Option<f64>>()
            .map(|n| n / cards.len() as f64);
        self.temp_c = cards.iter().filter_map(|c| c.temp_c).reduce(f64::max);
        self.power_w = cards.iter().map(|c| c.power_w).sum();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn linux_memory_load_and_nvidia() {
        let mut s = Sample::default();
        s.linux(
            "MemTotal: 8192 kB\nMemAvailable: 2048 kB",
            "0.12 0.1 0.2 1/50 12",
        );
        assert_eq!(
            (s.ram_mib, s.ram_used_mib, s.load),
            (Some(8), Some(6), Some(0.12))
        );
        let gpus =
            s.nvidia("RTX 4090, 24000, 9000, 40, 67, 101.5\nRTX 4090, 24000, 5000, 30, 76, N/A");
        assert_eq!((gpus.len(), gpus[0].name.as_str()), (2, "RTX 4090"));
        assert_eq!(
            (s.vram_mib, s.vram_used_mib, s.temp_c, s.gpu_pct, s.power_w),
            (Some(48000), Some(14000), Some(76.), Some(35.), None)
        );
    }
    #[test]
    fn rocm_bytes_and_missing_fields() {
        let mut s = Sample::default();
        assert!(!s.amd(r#"{"card0":{"VRAM Total Memory (B)":"8589934592","VRAM Total Used Memory (B)":1073741824,"GPU use (%)":"52","Temperature (Sensor edge) (C)":"43.0","Average Graphics Package Power (W)":"N/A"}}"#).is_empty());
        assert_eq!(
            (s.vram_mib, s.vram_used_mib, s.gpu_pct, s.temp_c, s.power_w),
            (Some(8192), Some(1024), Some(52.), Some(43.), None)
        );
    }
    #[test]
    fn mac_page_sizes_and_chip() {
        let mut s = Sample::default();
        for page in [4096, 16384] {
            s.mac("8589934592",&format!("Mach Virtual Memory Statistics: (page size of {page} bytes)\nPages free: 512.\nPages inactive: 512."),"{ 1.24 1.1 1.3 }");
            assert_eq!(s.ram_used_mib, Some(8192 - page / 1024));
            assert_eq!(s.load, Some(1.24));
        }
        assert_eq!(
            display("  Chipset Model: Apple M2\n Total Number of Cores: 10"),
            (Some("Apple M2".into()), Some(10))
        );
    }
    #[test]
    fn unsupported_fields_stay_unknown() {
        let mut s = Sample::default();
        s.linux("MemTotal: 1024 kB\nMemAvailable: 9999 kB", "NaN");
        assert_eq!((s.ram_used_mib, s.load), (None, None));
        assert!(s.amd("{broken").is_empty());
        assert!(s.nvidia("not found").is_empty());
        s.mac("", "unexpected", "");
        assert!(s.ram_used_mib.is_none());
        assert_eq!(disk("disk 20 10 10 50% /"), Some(50.));
        assert_eq!(disk("unexpected"), None);
    }
    #[test]
    fn linux_cpu_network_disk_rates() {
        let proc = |cpu: &str, rx: u64, tx: u64, rd: u64, wr: u64| {
            format!(
                "@@stat\ncpu  {cpu}\ncpu0 1 2 3 4\n@@net\nInter-|   Receive\n face |bytes\n    lo: 999999 1 0 0 0 0 0 0 999999 1 0 0 0 0 0 0\n  eth0: {rx} 10 0 0 0 0 0 0 {tx} 10 0 0 0 0 0 0\ndocker0: 5000 1 0 0 0 0 0 0 5000 1 0 0 0 0 0 0\n@@disk\n 259 0 nvme0n1 10 0 {rd} 0 5 0 {wr} 0 0 0 0\n 259 1 nvme0n1p1 10 0 777 0 5 0 777 0 0 0 0\n 7 0 loop0 1 0 999 0 0 0 0 0 0 0 0\n@@uptime\n86400.52 100.0\n@@thermal\n45000\n61500\n"
            )
        };
        let (mut s, mut old, mut new) =
            (Sample::default(), Counters::new(0), Counters::new(10_000));
        s.linux_counters(
            &proc("100 0 100 800 0 0 0 0", 1000, 2000, 100, 200),
            &mut old,
        );
        s.linux_counters(
            &proc("150 0 150 850 50 0 0 0", 11_000, 4000, 300, 400),
            &mut new,
        );
        new.rates(&old, &mut s);
        assert_eq!(s.cpu_pct, Some(50.));
        assert_eq!((s.net_rx_bps, s.net_tx_bps), (Some(1000.), Some(200.)));
        assert_eq!(
            (s.disk_read_bps, s.disk_write_bps),
            (Some(10240.), Some(10240.))
        );
        assert_eq!((s.uptime_s, s.cpu_temp_c), (Some(86400), Some(61.5)));
        // A reboot resets counters: no negative rates.
        let mut reset = Counters::new(20_000);
        s = Sample::default();
        s.linux_counters(&proc("1 0 1 8 0 0 0 0", 1, 1, 1, 1), &mut reset);
        reset.rates(&new, &mut s);
        assert_eq!(
            (s.cpu_pct, s.net_rx_bps, s.disk_read_bps),
            (None, None, None)
        );

        s.linux(
            "MemTotal: 8192 kB\nMemAvailable: 2048 kB\nSwapTotal: 4096 kB\nSwapFree: 1024 kB",
            "0.50 0.40 0.30 1/50 12",
        );
        assert_eq!((s.swap_mib, s.swap_used_mib), (Some(4), Some(3)));
        assert_eq!(
            (s.load, s.load5, s.load15),
            (Some(0.5), Some(0.4), Some(0.3))
        );
        assert_eq!(
            cpu("16\nmodel name\t: AMD Ryzen 9 7950X 16-Core Processor\n"),
            (Some("AMD Ryzen 9 7950X 16-Core Processor".into()), Some(16))
        );
    }

    #[test]
    fn mac_top_netstat_and_sysctl() {
        let top = "Processes: 500 total\nCPU usage: 1.0% user, 1.0% sys, 98.0% idle\nDisks: 100/1G read, 50/512M written.\n\nCPU usage: 12.5% user, 7.5% sys, 80.0% idle\nDisks: 120/2G read, 60/1024M written.\n";
        let net = |rx: u64| {
            format!("Name  Mtu   Network       Address            Ipkts Ierrs     Ibytes    Opkts Oerrs     Obytes  Coll\nlo0   16384 <Link#1>                        100     0      5000      100     0      5000     0\nen0   1500  <Link#11>   aa:bb:cc:dd:ee:ff  200     0 {rx}      100     0      3000     0\nen0   1500  192.168.1     192.168.1.20     200     -      9999      100     -      9999     -\nutun0 1380  <Link#20>                       10     0      7777       10     0      7777     0\n")
        };
        let sys = "total = 2048.00M  used = 512.00M  free = 1536.00M  (encrypted)\n{ sec = 1700000000, usec = 0 } Tue Nov 14 22:13:20 2023\n";
        let (mut s, mut old, mut new) =
            (Sample::default(), Counters::new(0), Counters::new(15_000));
        s.mac_extra(top, &net(1000), sys, 1_700_000_600_000, &mut old);
        s.mac_extra(
            top.replace("2G read", "3G read").as_str(),
            &net(16_000),
            sys,
            1_700_000_600_000,
            &mut new,
        );
        new.rates(&old, &mut s);
        assert_eq!(s.cpu_pct, Some(20.));
        assert_eq!((s.net_rx_bps, s.net_tx_bps), (Some(1000.), Some(0.)));
        assert_eq!(s.disk_read_bps, Some((1u64 << 30) as f64 / 15.));
        assert_eq!(
            (s.swap_mib, s.swap_used_mib, s.uptime_s),
            (Some(2048), Some(512), Some(600))
        );
        s.apple_gpu("\"Device Utilization %\"=37");
        assert_eq!(s.gpu_pct, Some(37.));
        assert_eq!(
            cpu("Apple M2 Pro\n12\n"),
            (Some("Apple M2 Pro".into()), Some(12))
        );
    }

    #[test]
    fn disks_and_processes() {
        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/nvme0n1p2 976762584 488381292 488381292 50% /\ntmpfs 1024 0 1024 0% /run\n/dev/loop0 1000 1000 0 100% /snap/core/1\n/dev/sda1 2097152 1048576 1048576 50% /mnt/models data\n/dev/disk3s1s1 494384795 10 400 1% /\n/dev/disk3s5 494384795 300000000 1 70% /System/Volumes/Data\n/dev/disk3s6 494384795 1 1 1% /System/Volumes/VM\n";
        let d = disks(df);
        assert_eq!(
            d.iter()
                .map(|d| (d.mount.as_str(), d.used_mib))
                .collect::<Vec<_>>(),
            [
                ("/", 476934),
                ("/mnt/models data", 1024),
                ("/System/Volumes/Data", 292968)
            ]
        );
        let p = processes(
            "  812  41.5 13631488 /usr/local/bin/ollama runner\n 1 0.1 2048 systemd\nbad row\n",
        );
        assert_eq!(
            p.iter()
                .map(|p| (p.pid, p.name.as_str(), p.rss_mib))
                .collect::<Vec<_>>(),
            [(812, "ollama runner", 13312), (1, "systemd", 2)]
        );
    }
}
