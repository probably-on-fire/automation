//! Finding an item in a station's library (track A): `/api/v1/stations/{id}/library`.
//!
//! A stub until its track fills it in: it answers nothing, so every such route is 404.

use super::{ApiRequest, Principal, Reply, RouteSet};

/// The route set; given to [`super::start`] by the supervisor.
#[derive(Debug, Default)]
pub struct LibraryRoutes;

impl RouteSet for LibraryRoutes {
    fn handle(&self, _req: &ApiRequest<'_>, _who: Principal) -> Option<Reply> {
        None
    }
}
