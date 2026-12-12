use bytes::Bytes;
use http_body_util::Full;
use hyper::{Method, Request, Response, StatusCode, header};
use std::sync::atomic::{AtomicBool, Ordering};
use subtle::ConstantTimeEq;
use tokio::time::Instant;

pub struct State {
    authority: String,
    origin: String,
    auth: String,
    payload: Bytes,
    expires: Instant,
    redeemed: AtomicBool,
}

type Reply = Response<Full<Bytes>>;

fn reply(status: StatusCode, content_type: &str, body: Bytes) -> Reply {
    Response::builder().status(status)
        .header(header::CONTENT_TYPE,content_type)
        .header(header::CACHE_CONTROL,"no-store")
        .header("Referrer-Policy","no-referrer")
        .header("X-Content-Type-Options","nosniff")
        .header("X-Frame-Options","DENY")
        .header("Cross-Origin-Resource-Policy","same-origin")
        .header("Cross-Origin-Opener-Policy","same-origin")
        .header("Content-Security-Policy","default-src 'none'; img-src 'self'; script-src 'self'; connect-src 'self'; style-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'")
        .body(Full::new(body)).expect("static HTTP response headers")
}

impl State {
    pub fn new(authority: String, token: String, payload: Vec<u8>, expires: Instant) -> Self {
        Self {
            origin: format!("https://{authority}"),
            authority,
            auth: format!("Bearer {token}"),
            payload: payload.into(),
            expires,
            redeemed: AtomicBool::new(false),
        }
    }

    pub fn respond<B>(&self, request: &Request<B>) -> Reply {
        let denied = || {
            reply(
                StatusCode::NOT_FOUND,
                "text/plain",
                Bytes::from_static(b"Unavailable"),
            )
        };
        let h = request.headers();
        if request.uri().query().is_some()
            || request.uri().authority().is_some()
            || h.get_all(header::HOST).iter().count() != 1
            || !h
                .get(header::HOST)
                .is_some_and(|x| x.as_bytes() == self.authority.as_bytes())
            || h.contains_key(header::TRANSFER_ENCODING)
            || h.get(header::CONTENT_LENGTH).is_some_and(|x| x != "0")
            || Instant::now() >= self.expires
        {
            return denied();
        }
        match (request.method(), request.uri().path()) {
            (&Method::GET, "/brand.svg") => reply(
                StatusCode::OK,
                "image/svg+xml",
                Bytes::from_static(include_bytes!("../../assets/brand/header-light.svg")),
            ),
            (&Method::GET, "/") => reply(
                StatusCode::OK,
                "text/html; charset=utf-8",
                Bytes::from_static(include_bytes!("../web/index.html")),
            ),
            (&Method::GET, "/style.css") => reply(
                StatusCode::OK,
                "text/css",
                Bytes::from_static(include_bytes!("../web/style.css")),
            ),
            (&Method::GET, "/app.js") => reply(
                StatusCode::OK,
                "text/javascript",
                Bytes::from_static(include_bytes!("../web/app.js")),
            ),
            (&Method::POST, "/receive") => {
                let Some(value) = h.get(header::AUTHORIZATION) else {
                    return denied();
                };
                if h.get_all(header::AUTHORIZATION).iter().count() != 1
                    || h.get_all(header::ORIGIN).iter().count() != 1
                    || !h
                        .get(header::ORIGIN)
                        .is_some_and(|origin| origin.as_bytes() == self.origin.as_bytes())
                    || !h
                        .get("Sec-Fetch-Site")
                        .is_some_and(|site| site == "same-origin")
                    || !bool::from(value.as_bytes().ct_eq(self.auth.as_bytes()))
                    || self
                        .redeemed
                        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                        .is_err()
                {
                    return denied();
                }
                reply(
                    StatusCode::OK,
                    "application/octet-stream",
                    self.payload.clone(),
                )
            }
            _ => denied(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::Arc, thread, time::Duration};

    fn ready() -> State {
        State::new(
            "localhost".to_owned(),
            "fixture".to_owned(),
            vec![1, 2, 3],
            Instant::now() + Duration::from_secs(10),
        )
    }

    fn post(origin: &str, token: &str) -> Request<()> {
        Request::post("/receive")
            .header("host", "localhost")
            .header("origin", origin)
            .header("sec-fetch-site", "same-origin")
            .header("authorization", format!("Bearer {token}"))
            .body(())
            .unwrap()
    }

    #[test]
    fn only_a_matching_origin_and_secret_can_redeem() {
        let state = ready();
        for request in [
            post("https://untrusted.example", "fixture"),
            post("https://localhost", "another"),
            Request::get("/receive")
                .header("host", "localhost")
                .body(())
                .unwrap(),
            Request::get("/?token=fixture")
                .header("host", "localhost")
                .body(())
                .unwrap(),
            Request::get("/")
                .header("host", "wrong.example")
                .body(())
                .unwrap(),
        ] {
            assert_eq!(state.respond(&request).status(), StatusCode::NOT_FOUND);
        }
        let approved = post("https://localhost", "fixture");
        assert_eq!(state.respond(&approved).status(), StatusCode::OK);
        assert_eq!(state.respond(&approved).status(), StatusCode::NOT_FOUND);
    }

    #[test]
    fn one_winner_under_concurrent_redemption() {
        let state = Arc::new(ready());
        let jobs: Vec<_> = (0..12)
            .map(|_| {
                let state = state.clone();
                thread::spawn(move || {
                    state
                        .respond(&post("https://localhost", "fixture"))
                        .status()
                })
            })
            .collect();
        let winners = jobs
            .into_iter()
            .map(|job| job.join().unwrap())
            .filter(|status| *status == StatusCode::OK)
            .count();
        assert_eq!(winners, 1);
    }

    #[test]
    fn expiry_closes_access_even_for_the_correct_secret() {
        let mut state = ready();
        state.expires = Instant::now();
        assert_eq!(
            state
                .respond(&post("https://localhost", "fixture"))
                .status(),
            StatusCode::NOT_FOUND
        );
    }
}
