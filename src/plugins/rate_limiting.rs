use super::{AccessPlugin, Rejection};
use axum::http::{HeaderMap, StatusCode};
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

pub(super) struct RateLimiting {
    limit: u32,
    duration: Duration,
    window: Mutex<(Instant, u32)>,
}

impl RateLimiting {
    pub(super) fn new(limit: u32, seconds: u32) -> Self {
        Self {
            limit,
            duration: Duration::from_secs(seconds.into()),
            window: Mutex::new((Instant::now(), 0)),
        }
    }

    fn admit(&self, now: Instant) -> bool {
        let mut window = self.window.lock().unwrap_or_else(|err| err.into_inner());
        if now.saturating_duration_since(window.0) >= self.duration {
            *window = (now, 0);
        }
        if window.1 >= self.limit {
            return false;
        }
        window.1 += 1;
        true
    }
}

impl AccessPlugin for RateLimiting {
    fn access(&self, _: &mut HeaderMap) -> Result<(), Rejection> {
        if self.admit(Instant::now()) {
            Ok(())
        } else {
            Err((
                StatusCode::TOO_MANY_REQUESTS,
                "Route rate limit exceeded".into(),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_reopens_at_boundary() {
        let limiter = RateLimiting::new(1, 10);
        let start = limiter.window.lock().unwrap().0;
        assert!(limiter.admit(start));
        assert!(!limiter.admit(start + Duration::from_secs(9)));
        assert!(limiter.admit(start + Duration::from_secs(10)));
    }
}
