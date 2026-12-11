//! The assistant's switch and the requests waiting for a person (track A): `/api/v1/stations/{id}/access` and `/api/v1/stations/{id}/waiting/{wid}`.
//!
//! A stub until its track fills it in: it answers nothing, so every such route is 404.

use super::{ApiRequest, Principal, Reply, RouteSet};

/// The route set; given to [`super::start`] by the supervisor.
#[derive(Debug, Default)]
pub struct AccessRoutes;

impl RouteSet for AccessRoutes {
    fn handle(&self, _req: &ApiRequest<'_>, _who: Principal) -> Option<Reply> {
        None
    }
}
