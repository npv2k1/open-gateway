//! Persistent admission and usage counters for upstream LLM credentials.

use super::Storage;
use crate::config::UpstreamKeyLimits;
use rusqlite::{params, Connection, OptionalExtension, TransactionBehavior};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum UpstreamCounter {
    Rpm,
    Rpd,
    Tpm,
    Tpd,
    Ash,
    Asd,
    MaxTokens,
    MaxBudgetUsd,
}

impl UpstreamCounter {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Rpm => "rpm",
            Self::Rpd => "rpd",
            Self::Tpm => "tpm",
            Self::Tpd => "tpd",
            Self::Ash => "ash",
            Self::Asd => "asd",
            Self::MaxTokens => "max_tokens",
            Self::MaxBudgetUsd => "max_budget_usd",
        }
    }

    pub(crate) fn window(self, now: i64) -> i64 {
        match self {
            Self::Rpm | Self::Tpm => now.div_euclid(60),
            Self::Ash => now.div_euclid(3600),
            Self::Rpd | Self::Tpd | Self::Asd => now.div_euclid(86400),
            Self::MaxTokens | Self::MaxBudgetUsd => 0,
        }
    }

    pub(crate) fn counts_requests(self) -> bool {
        matches!(self, Self::Rpm | Self::Rpd)
    }
}

impl UpstreamKeyLimits {
    pub(crate) fn counters(self) -> impl Iterator<Item = (UpstreamCounter, f64)> {
        [
            (UpstreamCounter::Rpm, self.rpm.map(|limit| limit as f64)),
            (UpstreamCounter::Rpd, self.rpd.map(|limit| limit as f64)),
            (UpstreamCounter::Tpm, self.tpm.map(|limit| limit as f64)),
            (UpstreamCounter::Tpd, self.tpd.map(|limit| limit as f64)),
            (UpstreamCounter::Ash, self.ash.map(|limit| limit as f64)),
            (UpstreamCounter::Asd, self.asd.map(|limit| limit as f64)),
            (
                UpstreamCounter::MaxTokens,
                self.max_tokens.map(|limit| limit as f64),
            ),
            (UpstreamCounter::MaxBudgetUsd, self.max_budget_usd),
        ]
        .into_iter()
        .filter_map(|(counter, limit)| Some((counter, limit?)))
    }

    pub fn includes(self, counter: UpstreamCounter) -> bool {
        self.counters().any(|(configured, _)| configured == counter)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct UpstreamQuotaCounter {
    pub counter: UpstreamCounter,
    pub used: f64,
    pub limit: f64,
    pub exhausted: bool,
}

pub(crate) struct UpstreamQuotaTicket {
    key_id: String,
    counters: Vec<(UpstreamCounter, i64, i64)>,
}

#[derive(Default)]
struct CounterState {
    window: i64,
    used: f64,
    generation: i64,
}

impl CounterState {
    fn read(conn: &Connection, id: &str, counter: UpstreamCounter) -> rusqlite::Result<Self> {
        Ok(conn
            .query_row(
                "SELECT window, used, generation FROM llm_upstream_key_counters
             WHERE key_id = ?1 AND counter = ?2",
                params![id, counter.name()],
                |row| {
                    Ok(Self {
                        window: row.get(0)?,
                        used: row.get(1)?,
                        generation: row.get(2)?,
                    })
                },
            )
            .optional()?
            .unwrap_or_default())
    }

    fn used_at(&self, window: i64) -> f64 {
        if window == self.window {
            self.used
        } else {
            0.0
        }
    }

    fn write(&self, conn: &Connection, id: &str, counter: UpstreamCounter) -> rusqlite::Result<()> {
        conn.execute(
            "INSERT INTO llm_upstream_key_counters (key_id, counter, window, used, generation)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(key_id, counter) DO UPDATE
             SET window = excluded.window, used = excluded.used, generation = excluded.generation",
            params![id, counter.name(), self.window, self.used, self.generation],
        )?;
        Ok(())
    }
}

impl Storage {
    pub(crate) fn admit_upstream_key(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
        now: i64,
    ) -> anyhow::Result<Option<UpstreamQuotaTicket>> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut ticket = UpstreamQuotaTicket {
            key_id: key_id.into(),
            counters: Vec::new(),
        };
        for (counter, limit) in limits.counters() {
            let window = counter.window(now);
            let mut state = CounterState::read(&tx, key_id, counter)?;
            let used = state.used_at(window);
            if used >= limit {
                return Ok(None);
            }
            if counter.counts_requests() {
                state.window = window;
                state.used = used + 1.0;
                state.write(&tx, key_id, counter)?;
            } else {
                ticket.counters.push((counter, window, state.generation));
            }
        }
        tx.commit()?;
        Ok(Some(ticket))
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn settle_upstream_key(
        &self,
        ticket: UpstreamQuotaTicket,
        total_tokens: u64,
        cost_usd: Option<f64>,
    ) -> anyhow::Result<()> {
        self.settle_upstream_key_with_audio(ticket, total_tokens, 0.0, cost_usd)
    }

    pub(crate) fn settle_upstream_key_with_audio(
        &self,
        ticket: UpstreamQuotaTicket,
        total_tokens: u64,
        audio_seconds: f64,
        cost_usd: Option<f64>,
    ) -> anyhow::Result<()> {
        if ticket.counters.is_empty() {
            return Ok(());
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for (counter, window, generation) in ticket.counters {
            let amount = match counter {
                UpstreamCounter::MaxBudgetUsd => cost_usd
                    .filter(|value| value.is_finite() && *value >= 0.0)
                    .unwrap_or_default(),
                UpstreamCounter::Ash | UpstreamCounter::Asd => {
                    if audio_seconds.is_finite() && audio_seconds >= 0.0 {
                        audio_seconds
                    } else {
                        0.0
                    }
                }
                UpstreamCounter::Tpm | UpstreamCounter::Tpd | UpstreamCounter::MaxTokens => {
                    total_tokens as f64
                }
                UpstreamCounter::Rpm | UpstreamCounter::Rpd => 0.0,
            };
            let mut state = CounterState::read(&tx, &ticket.key_id, counter)?;
            // A reset or a newer minute must not take usage from an older request.
            if generation != state.generation || window < state.window {
                continue;
            }
            state.used = state.used_at(window) + amount;
            state.window = window;
            state.write(&tx, &ticket.key_id, counter)?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn upstream_quota_counters(
        &self,
        key_id: &str,
        limits: UpstreamKeyLimits,
    ) -> anyhow::Result<Vec<UpstreamQuotaCounter>> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        let now = chrono::Utc::now().timestamp();
        limits
            .counters()
            .map(|(counter, limit)| {
                let used = CounterState::read(&conn, key_id, counter)?.used_at(counter.window(now));
                Ok(UpstreamQuotaCounter {
                    counter,
                    used,
                    limit,
                    exhausted: used >= limit,
                })
            })
            .collect()
    }

    pub fn reset_upstream_quota(
        &self,
        key_id: &str,
        counter: UpstreamCounter,
    ) -> anyhow::Result<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|_| anyhow::anyhow!("DB lock poisoned"))?;
        conn.execute(
            "INSERT INTO llm_upstream_key_counters (key_id, counter, window, used, generation)
             VALUES (?1, ?2, ?3, 0, 1)
             ON CONFLICT(key_id, counter) DO UPDATE
             SET window = excluded.window, used = 0, generation = generation + 1",
            params![
                key_id,
                counter.name(),
                counter.window(chrono::Utc::now().timestamp())
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admitting_spends_request_quota_atomically_and_reset_is_per_counter() {
        let db = Storage::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp().div_euclid(86400) * 86400 + 600;
        let limits = UpstreamKeyLimits {
            rpm: Some(1),
            rpd: Some(2),
            ..Default::default()
        };
        assert!(db.admit_upstream_key("k", limits, now).unwrap().is_some());
        assert!(db.admit_upstream_key("k", limits, now).unwrap().is_none());
        assert!(db
            .admit_upstream_key("k", limits, now + 60)
            .unwrap()
            .is_some());
        assert!(db
            .admit_upstream_key("k", limits, now + 60)
            .unwrap()
            .is_none());
        db.reset_upstream_quota("k", UpstreamCounter::Rpd).unwrap();
        // Resetting RPD leaves the minute counter full.
        assert!(db
            .admit_upstream_key("k", limits, now + 60)
            .unwrap()
            .is_none());
        db.reset_upstream_quota("k", UpstreamCounter::Rpm).unwrap();
        assert!(db
            .admit_upstream_key("k", limits, now + 60)
            .unwrap()
            .is_some());
    }

    #[test]
    fn usage_from_before_a_reset_does_not_refill_that_counter() {
        let db = Storage::open_in_memory().unwrap();
        let now = chrono::Utc::now().timestamp();
        let limits = UpstreamKeyLimits {
            tpm: Some(10),
            max_tokens: Some(20),
            max_budget_usd: Some(1.0),
            ..Default::default()
        };
        let first = db.admit_upstream_key("k", limits, now).unwrap().unwrap();
        db.reset_upstream_quota("k", UpstreamCounter::MaxBudgetUsd)
            .unwrap();
        db.settle_upstream_key(first, 10, Some(2.0)).unwrap();
        let counters = db.upstream_quota_counters("k", limits).unwrap();
        assert!(counters
            .iter()
            .any(|entry| entry.counter == UpstreamCounter::Tpm && entry.exhausted));
        assert!(counters
            .iter()
            .any(|entry| entry.counter == UpstreamCounter::MaxTokens && entry.used == 10.0));
        assert!(counters
            .iter()
            .any(|entry| entry.counter == UpstreamCounter::MaxBudgetUsd && entry.used == 0.0));
        assert!(db
            .admit_upstream_key("k", limits, now + 60)
            .unwrap()
            .is_some());
    }

    #[test]
    fn tpd_and_audio_seconds_windows_track_and_reset_independently() {
        let db = Storage::open_in_memory().unwrap();
        let day_start = chrono::Utc::now().timestamp().div_euclid(86400) * 86400 + 60;
        let tpd_limits = UpstreamKeyLimits {
            tpd: Some(100),
            ..Default::default()
        };
        let t1 = db
            .admit_upstream_key("llm-k", tpd_limits, day_start)
            .unwrap()
            .unwrap();
        db.settle_upstream_key(t1, 100, None).unwrap();
        assert!(db
            .admit_upstream_key("llm-k", tpd_limits, day_start + 3600)
            .unwrap()
            .is_none());
        assert!(db
            .admit_upstream_key("llm-k", tpd_limits, day_start + 86400)
            .unwrap()
            .is_some());

        let audio_limits = UpstreamKeyLimits {
            ash: Some(60),
            asd: Some(100),
            ..Default::default()
        };
        let a1 = db
            .admit_upstream_key("stt-k", audio_limits, day_start)
            .unwrap()
            .unwrap();
        db.settle_upstream_key_with_audio(a1, 0, 60.0, None)
            .unwrap();
        // ASH exhausted in same hour
        assert!(db
            .admit_upstream_key("stt-k", audio_limits, day_start + 60)
            .unwrap()
            .is_none());
        // Next hour clears ASH, ASD still has 40s left
        let a2 = db
            .admit_upstream_key("stt-k", audio_limits, day_start + 3600)
            .unwrap()
            .unwrap();
        db.settle_upstream_key_with_audio(a2, 0, 45.0, None)
            .unwrap();
        // ASD now 105 >= 100 -> blocked even in the following hour
        assert!(db
            .admit_upstream_key("stt-k", audio_limits, day_start + 7200)
            .unwrap()
            .is_none());
        // Resetting ASD allows admission again in the new hour
        db.reset_upstream_quota("stt-k", UpstreamCounter::Asd)
            .unwrap();
        assert!(db
            .admit_upstream_key("stt-k", audio_limits, day_start + 7200)
            .unwrap()
            .is_some());
    }
}
