//! First-run setup (track D): `/api/v1/setup/…`, the person's key only, from this PC only.
//!
//! A stub until its track fills it in: it answers nothing, so every such route is 404.

use super::{ApiRequest, Principal, Reply, RouteSet};

/// The route set; given to [`super::start`] by the supervisor.
#[derive(Debug, Default)]
pub struct SetupRoutes;

impl RouteSet for SetupRoutes {
    fn handle(&self, _req: &ApiRequest<'_>, _who: Principal) -> Option<Reply> {
        None
    }
}
