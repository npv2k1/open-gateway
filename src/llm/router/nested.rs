use crate::{
    config::MAX_COMBO_DEPTH,
    llm::{
        selector::{LlmSelector, ResolvedRoute, ResolvedTarget},
        types::IngressFormat,
    },
    request_trace::{Branch, Target},
};
use axum::http::StatusCode;
use std::time::{Duration, Instant};
use tokio::time::Instant as Deadline;

const DEFAULT_MAX_SENDS: u32 = 16;
const MIN_DEFAULT_TIMEOUT_SECONDS: u64 = 60;

pub(super) struct SendBudget {
    remaining: u32,
    deadline: Deadline,
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
pub(super) enum Limit {
    #[error("Nested combo exceeded its deadline")]
    Deadline,
    #[error("Nested combo exhausted its upstream send budget")]
    Sends,
}

impl Limit {
    pub(super) fn status(self) -> StatusCode {
        match self {
            Self::Deadline => StatusCode::GATEWAY_TIMEOUT,
            Self::Sends => StatusCode::SERVICE_UNAVAILABLE,
        }
    }
}

impl SendBudget {
    pub(super) fn new(
        started: Instant,
        default_timeout_seconds: u64,
        timeout_seconds: Option<u64>,
        max_sends: Option<u32>,
    ) -> Self {
        let started = Deadline::from_std(started);
        let seconds =
            timeout_seconds.unwrap_or(default_timeout_seconds.max(MIN_DEFAULT_TIMEOUT_SECONDS));
        Self {
            remaining: max_sends.unwrap_or(DEFAULT_MAX_SENDS),
            deadline: started
                .checked_add(Duration::from_secs(seconds))
                .unwrap_or_else(|| started + Duration::from_secs(86_400)),
        }
    }

    pub(super) fn deadline(&self) -> Deadline {
        self.deadline
    }

    pub(super) fn check(&self) -> Result<Duration, Limit> {
        let time_left = self.deadline.saturating_duration_since(Deadline::now());
        if time_left.is_zero() {
            Err(Limit::Deadline)
        } else if self.remaining == 0 {
            Err(Limit::Sends)
        } else {
            Ok(time_left)
        }
    }

    pub(super) fn take_send(&mut self) -> Result<Duration, Limit> {
        let time_left = self.check()?;
        self.remaining -= 1;
        Ok(time_left)
    }
}

/// A frame walks one combo's direct choices. A child consumes a parent attempt
/// only when a leaf in that child is admitted, regardless of the child's retries.
struct Frame {
    id: String,
    cooldown_seconds: u64,
    max_attempts: usize,
    targets: std::vec::IntoIter<ResolvedTarget>,
    attempted: usize,
    counted_by_parent: bool,
    trace: Option<Branch>,
    last_status: Option<StatusCode>,
}

impl Frame {
    fn new(route: ResolvedRoute, trace: Option<Branch>) -> Self {
        Self {
            max_attempts: (1 + route.max_retries as usize).min(route.targets.len()),
            id: route.virtual_model_id,
            cooldown_seconds: route.cooldown_seconds,
            targets: route.targets.into_iter(),
            attempted: 0,
            counted_by_parent: false,
            trace,
            last_status: None,
        }
    }

    fn finish(self) {
        if let Some(trace) = self.trace {
            trace.finish(self.last_status);
        }
    }
}

pub(super) struct Walk {
    stack: Vec<Frame>,
    pub(super) admitted_leaves: u32,
}

impl Walk {
    pub(super) fn new(route: ResolvedRoute) -> Self {
        Self {
            stack: vec![Frame::new(route, None)],
            admitted_leaves: 0,
        }
    }

    pub(super) fn next(&mut self, selector: &LlmSelector) -> Option<ResolvedTarget> {
        while let Some(frame) = self.stack.last_mut() {
            let target = (frame.attempted < frame.max_attempts)
                .then(|| frame.targets.next())
                .flatten();
            let Some(target) = target else {
                self.stack.pop().expect("active combo").finish();
                continue;
            };
            let Some(child) = target.combo.as_deref() else {
                return Some(target);
            };
            if self.stack.len() >= MAX_COMBO_DEPTH
                || self.stack.iter().any(|frame| frame.id == child)
            {
                continue;
            }
            let trace = self.enter(|| {
                Branch::start(Target {
                    combo: Some(child),
                    ..Default::default()
                })
            });
            let resolve = || selector.resolve_child_combo(child);
            let route = match &trace {
                Some(trace) => trace.enter(resolve),
                None => resolve(),
            };
            match route {
                Ok(route) => self.stack.push(Frame::new(route, trace)),
                Err(_) => {
                    if let Some(trace) = trace {
                        trace.finish(Some(StatusCode::SERVICE_UNAVAILABLE));
                    }
                }
            }
        }
        None
    }

    pub(super) fn current(&self) -> (&str, u64) {
        let frame = self.stack.last().expect("leaf has a combo");
        (&frame.id, frame.cooldown_seconds)
    }

    pub(super) fn enter<T>(&self, f: impl FnOnce() -> T) -> T {
        match self.trace() {
            Some(trace) => trace.enter(f),
            None => f(),
        }
    }

    pub(super) fn trace(&self) -> Option<&Branch> {
        self.stack
            .iter()
            .rev()
            .find_map(|frame| frame.trace.as_ref())
    }

    pub(super) fn admit_leaf(&mut self) {
        self.admitted_leaves += 1;
        let mut frames = self.stack.iter_mut().rev();
        let mut current = frames.next().expect("leaf has a combo");
        current.attempted += 1;
        for parent in frames {
            if std::mem::replace(&mut current.counted_by_parent, true) {
                break;
            }
            parent.attempted += 1;
            current = parent;
        }
    }

    pub(super) fn status(&mut self, status: StatusCode) {
        for frame in &mut self.stack {
            frame.last_status = Some(status);
        }
    }

    pub(super) fn finish(&mut self, status: StatusCode) {
        self.status(status);
        while let Some(frame) = self.stack.pop() {
            frame.finish();
        }
    }
}

pub(super) fn require_flat(route: ResolvedRoute) -> Result<ResolvedRoute, String> {
    if route.targets.iter().any(|target| target.combo.is_some()) {
        Err("Nested combos are available only for chat requests".into())
    } else {
        Ok(route)
    }
}

pub(super) fn is_chat(ingress: IngressFormat) -> bool {
    matches!(
        ingress,
        IngressFormat::OpenAi | IngressFormat::Anthropic | IngressFormat::Gemini
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deadline_applies_even_with_sends_remaining() {
        let mut budget = SendBudget::new(Instant::now() - Duration::from_secs(60), 30, None, None);
        assert!(matches!(budget.take_send(), Err(Limit::Deadline)));
        assert_eq!(budget.remaining, DEFAULT_MAX_SENDS);
    }

    #[test]
    fn root_limits_override_defaults_and_default_timeout_has_a_floor() {
        let started = Instant::now();
        let budget = |default, timeout, sends| SendBudget::new(started, default, timeout, sends);
        let deadline_after = |seconds| Deadline::from_std(started) + Duration::from_secs(seconds);
        assert_eq!(budget(30, None, None).deadline(), deadline_after(60));
        assert_eq!(budget(180, None, None).deadline(), deadline_after(180));
        let mut custom = budget(180, Some(240), Some(1));
        assert_eq!(custom.deadline(), deadline_after(240));
        assert!(custom.take_send().is_ok());
        assert!(matches!(custom.take_send(), Err(Limit::Sends)));
    }
}
