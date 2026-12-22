//! See docs/pg-migration-contract.md for the owner and scope of this module.

use crate::AppState;
use axum::Router;

pub(super) fn routes(app: Router<AppState>, _base: &str) -> Router<AppState> {
    app
}
