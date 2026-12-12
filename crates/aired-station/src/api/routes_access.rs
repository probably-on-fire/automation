//! The assistant's switch and the requests waiting for a person (track A): `/api/v1/stations/{id}/access` and `/api/v1/stations/{id}/waiting/{wid}`.
//!
//! Until track A fills it in, it fails closed where the plan says only a person may act: the
//! assistant's key is answered 403 [`PERSON_ONLY`] for `PUT …/access` (the switch) and
//! `POST …/waiting/{wid}` (Allow / Don't allow). Everything else falls through (404).

use super::{ApiRequest, Principal, Reply, RouteSet};
use crate::access::{PERSON_ONLY, PERSON_ONLY_WORDS};

/// The route set; given to [`super::start`] by the supervisor.
#[derive(Debug, Default)]
pub struct AccessRoutes;

impl RouteSet for AccessRoutes {
    fn handle(&self, req: &ApiRequest<'_>, who: Principal) -> Option<Reply> {
        let person_only = match (req.method, &req.segments[..]) {
            ("PUT", ["", "api", "v1", "stations", _, "access"]) => true,
            ("POST", ["", "api", "v1", "stations", _, "waiting", _]) => true,
            _ => false,
        };
        (person_only && who == Principal::Assistant).then(|| Reply::refused(403, PERSON_ONLY, PERSON_ONLY_WORDS))
    }
}
