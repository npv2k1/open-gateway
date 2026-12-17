use super::{
    parse::{self, Sample},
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
    async fn linux(&mut self, session: &Session, detect: bool, sample: &mut Sample) {
        const NVIDIA: &str = concat!(
            "nvidia-smi --query-gpu=name,memory.total,memory.used,",
            "utilization.gpu,temperature.gpu,power.draw --format=csv,noheader,nounits"
        );
        let (mem, load, gpu) = tokio::join!(
            read(session, "cat /proc/meminfo"),
            read(session, "cat /proc/loadavg"),
            read(session, NVIDIA)
        );
        sample.linux(&mem, &load);
        self.chip = sample.nvidia(&gpu);
        self.gpu_kind = Some(if self.chip.is_some() {
            "nvidia"
        } else if sample.amd(
            &read(
                session,
                "rocm-smi --showmeminfo vram --showuse --showtemp --showpower --json",
            )
            .await,
        ) {
            "amd"
        } else {
            "cpu"
        });
        if detect {
            let (dist, unit) = tokio::join!(
                read(session, "cat /etc/os-release"),
                read(
                    session,
                    "systemctl show ollama.service -p LoadState --value"
                )
            );
            self.distro = parse::distro(&dist);
            self.service_manager = (unit.trim() == "loaded").then_some("systemd");
        }
    }
    async fn mac(&mut self, session: &Session, detect: bool, sample: &mut Sample) {
        let (mem, vm, load) = tokio::join!(
            read(session, "sysctl -n hw.memsize"),
            read(session, "vm_stat"),
            read(session, "sysctl -n vm.loadavg")
        );
        sample.mac(&mem, &vm, &load);
        self.gpu_kind = Some(if self.arch.as_deref() == Some("arm64") {
            "apple_silicon"
        } else {
            "cpu"
        });
        if detect || self.ram_mib != sample.ram_mib {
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
        let mut rounds = 0u32;
        loop {
            let force = tokio::select! {
                _ = tick.tick() => rounds == 0,
                _ = self.detect.notified() => true,
            };
            rounds = (rounds + 1) % 20;
            let (uname, df, ps, version) = tokio::join!(
                read(session, "uname -sm"),
                read(session, "df -Pk /"),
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
            match os {
                Some("Linux") => profile.linux(session, detect, &mut sample).await,
                Some("macOS") => profile.mac(session, detect, &mut sample).await,
                _ => {}
            }
            profile.ram_mib = sample.ram_mib;
            profile.vram_mib = sample.vram_mib;
            sample.at = chrono::Utc::now().timestamp_millis();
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
            });
            let db = storage.clone();
            let host = host.clone();
            let key = name.to_owned();
            if !matches!(
                tokio::task::spawn_blocking(move || db.record_host_sample(&key, &host, &sample))
                    .await,
                Ok(Ok(()))
            ) {
                tracing::warn!(host = name, "Could not store compute host metrics");
            }
        }
    }
}
