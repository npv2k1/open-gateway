use super::{
    parse::{self, Counters, Disk, Gpu, Process, Sample},
    ssh::Session,
    ComputeHost, Ollama, Storage,
};
use russh::ChannelMsg;
use serde::Serialize;
use std::{
    sync::{Arc, RwLock},
    time::Duration,
};
use tokio::{
    sync::Notify,
    time::{interval, timeout, MissedTickBehavior},
};

#[derive(Default, Clone, Serialize)]
struct Profile {
    os: Option<&'static str>,
    arch: Option<String>,
    distro: Option<String>,
    gpu_kind: Option<&'static str>,
    chip: Option<String>,
    gpu_cores: Option<u64>,
    cpu_model: Option<String>,
    cpu_cores: Option<u64>,
    ram_mib: Option<u64>,
    vram_mib: Option<u64>,
    ollama_version: Option<String>,
    ollama_in_path: Option<bool>,
    ollama_port: u16,
    service_manager: Option<&'static str>,
}

#[derive(Clone, Serialize)]
pub(crate) struct Snapshot {
    profile: Profile,
    pub sample: Sample,
    pub ollama_up: bool,
    models: Option<Vec<String>>,
    gpus: Vec<Gpu>,
    disks: Vec<Disk>,
    processes: Vec<Process>,
}

/// Readings that are shown live but not kept in the metrics history.
#[derive(Default)]
struct Live {
    gpus: Vec<Gpu>,
    processes: Vec<Process>,
    counters: Counters,
}

pub(crate) struct Monitor {
    pub ollama: Ollama,
    latest: RwLock<Option<Snapshot>>,
    detect: Notify,
}

// Only static commands below may reach SSH. Never interpolate host or request data.
async fn read(session: &Session, command: &'static str) -> String {
    let limit = Duration::from_secs(4);
    let Ok(Ok(mut channel)) = timeout(limit, session.channel_open_session()).await else {
        return String::new();
    };
    let result = timeout(limit, async {
        channel.exec(true, command).await.ok()?;
        let mut out = Vec::new();
        while let Some(msg) = channel.wait().await {
            match msg {
                ChannelMsg::Data { data } if out.len() + data.len() <= 65536 => {
                    out.extend_from_slice(&data)
                }
                ChannelMsg::Data { .. } | ChannelMsg::Failure | ChannelMsg::ExitSignal { .. } => {
                    return None
                }
                ChannelMsg::ExitStatus { exit_status } if exit_status != 0 => return None,
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        String::from_utf8(out).ok()
    })
    .await;
    let _ = timeout(Duration::from_secs(1), channel.close()).await;
    result.ok().flatten().unwrap_or_default()
}

impl Profile {
    async fn linux(
        &mut self,
        session: &Session,
        detect: bool,
        sample: &mut Sample,
        live: &mut Live,
    ) {
        const NVIDIA: &str = concat!(
            "nvidia-smi --query-gpu=name,memory.total,memory.used,",
            "utilization.gpu,temperature.gpu,power.draw --format=csv,noheader,nounits"
        );
        const COUNTERS: &str = concat!(
            "echo @@stat; cat /proc/stat; echo @@net; cat /proc/net/dev; ",
            "echo @@disk; cat /proc/diskstats; echo @@uptime; cat /proc/uptime; ",
            "echo @@thermal; cat /sys/class/thermal/thermal_zone*/temp 2>/dev/null; true"
        );
        let (mem, load, gpu, counters, ps) = tokio::join!(
            read(session, "cat /proc/meminfo"),
            read(session, "cat /proc/loadavg"),
            read(session, NVIDIA),
            read(session, COUNTERS),
            read(
                session,
                "ps -eo pid=,pmem=,rss=,comm= --sort=-rss | head -n 10"
            )
        );
        sample.linux(&mem, &load);
        sample.linux_counters(&counters, &mut live.counters);
        live.processes = parse::processes(&ps);
        live.gpus = sample.nvidia(&gpu);
        let kind = if !live.gpus.is_empty() {
            "nvidia"
        } else {
            live.gpus = sample.amd(
                &read(
                    session,
                    "rocm-smi --showmeminfo vram --showuse --showtemp --showpower --json",
                )
                .await,
            );
            if live.gpus.is_empty() {
                "cpu"
            } else {
                "amd"
            }
        };
        self.gpu_kind = Some(kind);
        self.chip = (kind == "nvidia").then(|| live.gpus[0].name.clone());
        if detect {
            let (dist, unit, cpu) = tokio::join!(
                read(session, "cat /etc/os-release"),
                read(
                    session,
                    "systemctl show ollama.service -p LoadState --value"
                ),
                read(
                    session,
                    "nproc; grep -m1 'model name' /proc/cpuinfo || true"
                )
            );
            self.distro = parse::distro(&dist);
            self.service_manager = (unit.trim() == "loaded").then_some("systemd");
            (self.cpu_model, self.cpu_cores) = parse::cpu(&cpu);
        }
    }
    async fn mac(&mut self, session: &Session, detect: bool, sample: &mut Sample, live: &mut Live) {
        let (mem, vm, load) = tokio::join!(
            read(session, "sysctl -n hw.memsize"),
            read(session, "vm_stat"),
            read(session, "sysctl -n vm.loadavg")
        );
        sample.mac(&mem, &vm, &load);
        // top samples CPU over one second; its second report is the accurate one.
        let (top, net, sys, ps, gpu) = tokio::join!(
            read(session, "top -l 2 -n 0 -s 1"),
            read(session, "netstat -ibn"),
            read(session, "sysctl -n vm.swapusage kern.boottime"),
            read(session, "ps -Amco pid=,pmem=,rss=,comm= | head -n 10"),
            read(
                session,
                "ioreg -r -d 1 -c IOAccelerator | grep -o '\"Device Utilization %\"=[0-9]*'"
            )
        );
        let now = chrono::Utc::now().timestamp_millis();
        sample.mac_extra(&top, &net, &sys, now, &mut live.counters);
        sample.apple_gpu(&gpu);
        live.processes = parse::processes(&ps);
        self.gpu_kind = Some(if self.arch.as_deref() == Some("arm64") {
            "apple_silicon"
        } else {
            "cpu"
        });
        if detect || self.ram_mib != sample.ram_mib {
            let cpu = read(session, "sysctl -n machdep.cpu.brand_string hw.ncpu").await;
            (self.cpu_model, self.cpu_cores) = parse::cpu(&cpu);
            let (display, brew, app) = tokio::join!(
                read(session, "system_profiler SPDisplaysDataType"),
                read(session, "PATH=/opt/homebrew/bin:/usr/local/bin:/snap/bin:/Applications/Ollama.app/Contents/Resources:$PATH brew services list"),
                read(
                    session,
                    "test -d /Applications/Ollama.app && echo installed"
                )
            );
            (self.chip, self.gpu_cores) = parse::display(&display);
            self.service_manager = if brew
                .lines()
                .any(|l| l.split_whitespace().next() == Some("ollama"))
            {
                Some("brew")
            } else if app.trim() == "installed" {
                Some("app")
            } else {
                None
            };
        }
    }
}

impl Monitor {
    pub(super) fn new(ollama: Ollama) -> Self {
        Self {
            ollama,
            latest: Default::default(),
            detect: Notify::new(),
        }
    }
    pub(super) fn reset(&self) {
        *self.latest.write().unwrap() = None;
    }
    pub fn ollama_up(&self) -> bool {
        self.latest
            .read()
            .unwrap()
            .as_ref()
            .is_none_or(|s| s.ollama_up)
    }
    pub async fn test_ollama(&self) -> bool {
        let version = self.ollama.version().await;
        let up = version.is_some();
        if let Some(snapshot) = self.latest.write().unwrap().as_mut() {
            snapshot.ollama_up = up;
            snapshot.profile.ollama_version = version;
            if !up {
                snapshot.models = None;
            }
        }
        up
    }
    pub fn latest(&self) -> Option<Snapshot> {
        self.latest.read().unwrap().clone()
    }
    pub fn request_detection(&self) {
        self.detect.notify_one()
    }

    pub(super) async fn poll(
        &self,
        session: &Session,
        name: &str,
        host: &ComputeHost,
        storage: &Arc<Storage>,
    ) {
        let mut tick = interval(Duration::from_secs(15));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut profile = Profile::default();
        let mut previous = Counters::default();
        let mut rounds = 0u32;
        loop {
            let force = tokio::select! {
                _ = tick.tick() => rounds == 0,
                _ = self.detect.notified() => true,
            };
            rounds = (rounds + 1) % 20;
            let (uname, df, ps, version) = tokio::join!(
                read(session, "uname -sm"),
                read(session, "df -Pk"),
                self.ollama.get("ps"),
                self.ollama.version()
            );
            let mut parts = uname.split_whitespace();
            let os = match parts.next() {
                Some("Linux") => Some("Linux"),
                Some("Darwin") => Some("macOS"),
                _ => None,
            };
            let arch = parts.next().filter(|a| a.len() <= 32).map(str::to_owned);
            let detect = force || os != profile.os || arch != profile.arch;
            if detect {
                profile = Profile {
                    os,
                    arch,
                    ollama_port: host.ollama.port,
                    ..Default::default()
                };
                let path=read(session,"PATH=/opt/homebrew/bin:/usr/local/bin:/snap/bin:/Applications/Ollama.app/Contents/Resources:$PATH command -v ollama").await;
                profile.ollama_in_path = os.map(|_| !path.trim().is_empty());
            }
            profile.ollama_version = version;
            let mut sample = Sample {
                disk_pct: parse::disk(&df),
                ..Default::default()
            };
            sample.at = chrono::Utc::now().timestamp_millis();
            let mut live = Live {
                counters: Counters::new(sample.at),
                ..Default::default()
            };
            match os {
                Some("Linux") => profile.linux(session, detect, &mut sample, &mut live).await,
                Some("macOS") => profile.mac(session, detect, &mut sample, &mut live).await,
                _ => {}
            }
            live.counters.rates(&previous, &mut sample);
            previous = live.counters;
            profile.ram_mib = sample.ram_mib;
            profile.vram_mib = sample.vram_mib;
            *self.latest.write().unwrap() = Some(Snapshot {
                profile: profile.clone(),
                sample: sample.clone(),
                ollama_up: profile.ollama_version.is_some(),
                models: ps
                    .as_ref()
                    .and_then(|v| v["models"].as_array())
                    .map(|models| {
                        models
                            .iter()
                            .take(64)
                            .filter_map(|m| m["name"].as_str())
                            .map(|name| name.chars().take(160).collect())
                            .collect()
                    }),
                gpus: live.gpus,
                disks: parse::disks(&df),
                processes: live.processes,
            });
            let db = storage.clone();
            let host = host.clone();
            let key = name.to_owned();
            if crate::pg::ops_b::is_leader()
                && !matches!(
                tokio::task::spawn_blocking(move || db.record_host_sample(&key, &host, &sample))
                    .await,
                Ok(Ok(()))
            ) {
                tracing::warn!(host = name, "Could not store compute host metrics");
            }
        }
    }
}
