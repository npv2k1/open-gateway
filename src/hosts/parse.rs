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
pub(super) fn models(s: &str) -> Option<Vec<String>> {
    let mut lines = s.lines();
    if lines.next()?.split_whitespace().next()? != "NAME" {
        return None;
    }
    Some(
        lines
            .filter_map(|l| l.split_whitespace().next())
            .take(64)
            .map(|m| m.chars().take(160).collect())
            .collect(),
    )
}
pub(super) fn disk(s: &str) -> Option<f64> {
    pct(s
        .lines()
        .find(|l| l.split_whitespace().last() == Some("/"))?
        .split_whitespace()
        .nth(4)?)
}

impl Sample {
    pub fn linux(&mut self, mem: &str, load: &str) {
        self.load = number(load);
        if let Some(total) = count(mem, "MemTotal:") {
            self.ram_mib = Some(total / 1024);
            self.ram_used_mib = count(mem, "MemAvailable:")
                .and_then(|free| total.checked_sub(free))
                .map(|v| v / 1024);
        }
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
    pub fn nvidia(&mut self, data: &str) -> Option<String> {
        let mut cards = vec![];
        let mut name = None;
        for line in data.lines() {
            let parts: Vec<_> = line.split(',').map(str::trim).collect();
            if let [model, total, used, util, temp, power] = parts.as_slice() {
                if total.parse::<u64>().is_err() && pct(util).is_none() {
                    continue;
                }
                name.get_or_insert_with(|| model.chars().take(96).collect());
                cards.push(Sample {
                    vram_mib: total.parse().ok(),
                    vram_used_mib: used.parse().ok(),
                    gpu_pct: pct(util),
                    temp_c: number(temp),
                    power_w: number(power),
                    ..Default::default()
                });
            }
        }
        self.aggregate(&cards);
        name
    }
    pub fn amd(&mut self, data: &str) -> bool {
        let Ok(Value::Object(root)) = serde_json::from_str(data) else {
            return false;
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
            cards.push(Sample {
                vram_mib: get("VRAM Total Memory").map(|v| (v as u64) >> 20),
                vram_used_mib: get("VRAM Total Used Memory").map(|v| (v as u64) >> 20),
                gpu_pct: get("GPU use").filter(|v| *v <= 100.),
                temp_c: get("Temperature (Sensor edge)").or_else(|| get("Temperature")),
                power_w: get("Average Graphics Package Power")
                    .or_else(|| get("Current Socket Graphics Package Power")),
                ..Default::default()
            });
        }
        self.aggregate(&cards);
        !cards.is_empty()
    }
    fn aggregate(&mut self, cards: &[Sample]) {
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
        assert_eq!(
            s.nvidia("RTX 4090, 24000, 9000, 40, 67, 101.5\nRTX 4090, 24000, 5000, 30, 76, N/A")
                .as_deref(),
            Some("RTX 4090")
        );
        assert_eq!(
            (s.vram_mib, s.vram_used_mib, s.temp_c, s.gpu_pct, s.power_w),
            (Some(48000), Some(14000), Some(76.), Some(35.), None)
        );
    }
    #[test]
    fn rocm_bytes_and_missing_fields() {
        let mut s = Sample::default();
        assert!(s.amd(r#"{"card0":{"VRAM Total Memory (B)":"8589934592","VRAM Total Used Memory (B)":1073741824,"GPU use (%)":"52","Temperature (Sensor edge) (C)":"43.0","Average Graphics Package Power (W)":"N/A"}}"#));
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
        assert!(!s.amd("{broken"));
        assert!(s.nvidia("not found").is_none());
        s.mac("", "unexpected", "");
        assert!(s.ram_used_mib.is_none());
        assert_eq!(disk("disk 20 10 10 50% /"), Some(50.));
        assert_eq!(disk("unexpected"), None);
        assert_eq!(models("not installed"), None);
        assert_eq!(
            models("NAME ID SIZE\nqwen:7b abc 5GB").unwrap(),
            ["qwen:7b"]
        );
    }
}
