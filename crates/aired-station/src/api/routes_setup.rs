//! First-run setup (track D): `/api/v1/setup/…`, the person's key only, from this PC only.
//!
//! Until track D fills it in, it fails closed for every `/api/v1/setup/…` path: the
//! assistant's key is answered 403 [`PERSON_ONLY`], a request from another computer 403
//! [`THIS_PC_ONLY`], and anything else falls through (404). Track D keeps these two answers.

use super::{ApiRequest, Principal, Reply, RouteSet};
use crate::access::{PERSON_ONLY, PERSON_ONLY_WORDS, THIS_PC_ONLY, THIS_PC_ONLY_WORDS};

/// The route set; given to [`super::start`] by the supervisor.
#[derive(Debug, Default)]
pub struct SetupRoutes;

impl RouteSet for SetupRoutes {
    fn handle(&self, req: &ApiRequest<'_>, who: Principal) -> Option<Reply> {
        if !matches!(req.segments[..], ["", "api", "v1", "setup", ..]) {
            return None;
        }
        if who == Principal::Assistant {
            return Some(Reply::refused(403, PERSON_ONLY, PERSON_ONLY_WORDS));
        }
        if !req.peer_is_loopback {
            return Some(Reply::refused(403, THIS_PC_ONLY, THIS_PC_ONLY_WORDS));
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::http::Body;
    use crate::api::{Backend, test_backend::NoStations};

    fn answer(path: &str, who: Principal, loopback: bool) -> Option<(u16, Option<String>)> {
        let backend = NoStations;
        let req = ApiRequest {
            method: "POST",
            segments: path.split('/').collect(),
            query: Vec::new(),
            body: b"{}",
            peer_is_loopback: loopback,
            backend: &backend as &dyn Backend,
        };
        SetupRoutes.handle(&req, who).map(|r| match r.0 {
            Body::Json { status, body, .. } => (status, body["code"].as_str().map(str::to_owned)),
            _ => panic!("not JSON"),
        })
    }

    #[test]
    fn setup_fails_closed_until_built() {
        for path in ["/api/v1/setup/folders", "/api/v1/setup/apply", "/api/v1/setup"] {
            assert_eq!(answer(path, Principal::Assistant, true), Some((403, Some(PERSON_ONLY.into()))), "{path}");
            assert_eq!(answer(path, Principal::Assistant, false), Some((403, Some(PERSON_ONLY.into()))), "{path}");
            assert_eq!(answer(path, Principal::Operator, false), Some((403, Some(THIS_PC_ONLY.into()))), "{path}");
            assert_eq!(answer(path, Principal::Operator, true), None, "{path}: the person here falls through (404)");
        }
        assert_eq!(answer("/api/v1/setupx", Principal::Assistant, false), None);
        assert_eq!(answer("/api/v1/stations/wtst/status", Principal::Assistant, false), None);
    }
}
