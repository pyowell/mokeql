//! A separate process so the cache gauges reflect just this request.
#![cfg(all(target_os = "linux", target_pointer_width = "64"))]

#[path = "../../maintenance_clock.rs"]
mod maintenance_clock;
#[path = "../benches/support/mod.rs"]
mod support;

use std::time::Duration;
use support::{Cache, RS256_2048, Request, authn_jwt::metrics::stats};

#[test]
fn delayed_warm_request_leaves_maintenance_for_the_explicit_drain() {
    maintenance_clock::freeze();
    let request = Request::new(&RS256_2048, Cache::On);
    request.verify();
    // Cross Moka's 300 ms threshold with the first insert still pending.
    std::thread::sleep(Duration::from_millis(350));
    request.verify();
    assert_eq!(stats().hits, 1);
    assert_eq!(stats().entries, 0, "the hit ran pending maintenance");
    request.config.run_verified_token_cache_maintenance();
    assert_eq!(stats().entries, 1);
}
