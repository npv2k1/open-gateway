use super::{AccessPlugin, Rejection};
use axum::http::{HeaderMap, StatusCode};

pub(super) struct RequestTermination(pub(super) String);

impl AccessPlugin for RequestTermination {
    fn access(&self, _: &mut HeaderMap) -> Result<(), Rejection> {
        Err((StatusCode::SERVICE_UNAVAILABLE, self.0.clone()))
    }
}
