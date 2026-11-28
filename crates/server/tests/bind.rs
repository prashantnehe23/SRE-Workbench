//! S0.5 / R19: the server binds to loopback only.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;

use server::ServerError;

fn addr(s: &str) -> SocketAddr {
    s.parse().unwrap()
}

#[tokio::test]
async fn non_loopback_bind_is_refused() {
    for bad in [
        "0.0.0.0:0",
        "192.168.1.20:0",
        "10.0.0.5:0",
        "[::]:0",
        "[2001:db8::1]:0",
    ] {
        let err = server::bind(addr(bad)).await.unwrap_err();
        assert!(
            matches!(err, ServerError::NotLoopback { .. }),
            "{bad}: {err}"
        );
        assert!(
            err.to_string().contains("127.0.0.1"),
            "message should say what is allowed: {err}"
        );
    }
}

#[tokio::test]
async fn loopback_bind_is_accepted() {
    let listener = server::bind(addr("127.0.0.1:0")).await.unwrap();
    assert!(listener.local_addr().unwrap().ip().is_loopback());
}

#[test]
fn default_address_is_loopback() {
    assert!(server::DEFAULT_ADDR.ip().is_loopback());
}
