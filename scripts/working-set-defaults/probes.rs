//! Assert on the wire. A quota refusal must leave the old snapshot readable.
use super::*;
use futures_util::{StreamExt as _, stream};

fn ids(n: usize) -> Value {
    let mut q = names(n, 0);
    q["arguments"]["fields"] = json!(["TrackId_opendd"]);
    q
}

async fn quotas(lab: &Lab, temp: bool) {
    let _engine = lab.engine(&limits(temp), "paired").await;
    quota_cycle(lab, temp, Some(&lab.db)).await;
    let lag = lab.db.cleared();
    println!(
        "E quotas temp={temp} page=1/100/1000:0+1001=PAGE_SIZE set=1000+1/32768+1=TOO_LARGE principal=3+1/1001+1/32782+1=QUOTA intact cleanup_ms<={lag}"
    );
}

async fn occupancy(lab: &Lab, temp: bool, mib: usize) {
    let mut config = limits(temp);
    config["nodeBytes"] = json!(mib * MIB);
    let mut host = lab.engine(&config, "paired").await;
    let before = lab.sample(&mut host, "heap");
    let mut held = Vec::new();
    let mut denied = 0;
    for end in [1, 10, 100] {
        let mut attempts = stream::iter((held.len() + denied)..end)
            .map(|i| async move {
                let user = User::new(&lab.key, i);
                let (reply, _) = user.create(names(129, 0), None).await;
                (user, reply)
            })
            .buffered(4);
        while let Some((user, reply)) = attempts.next().await {
            if reply["result"]["isError"] == true {
                refused(&reply, "CAPACITY");
                denied += 1;
            } else {
                held.push((user, handle(&reply)));
            }
        }
        assert_eq!(held.len() + denied, end);
        assert!(!held.is_empty());
        let (user, first) = &held[0];
        let mut times = Vec::new();
        for _ in 0..100 {
            let (reply, t) = user.read(first).await;
            assert_eq!(page(&reply)["rows"].as_array().unwrap().len(), 100);
            times.push(t);
        }
        let t = Summary::from_samples(times).unwrap();
        let count = lab.db.pinned();
        assert_eq!(
            count,
            if temp {
                i64::try_from(held.len()).unwrap()
            } else {
                0
            }
        );
        let active = lab.sample(&mut host, "heap");
        println!(
            "E fill temp={temp} MiB={mib} attempts={end} ok={} CAPACITY={denied} page100_ns={}/{} leases={count} db_B={} delta_heap_B={} rss_B={}",
            held.len(),
            t.p50,
            t.p99,
            lab.db.space(),
            active.heap.cast_signed() - before.heap.cast_signed(),
            active.rss
        );
    }
    assert!(denied > 0);
    if temp && mib == 64 {
        assert_eq!(held.len(), 8);
    }
    let extra = User::new(&lab.key, 101);
    extra.refusal(names(129, 0), None, "CAPACITY").await;
    for (user, uri) in held {
        assert_eq!(user.page(&uri).await["rows"].as_array().unwrap().len(), 100);
        user.drop_set(&uri).await;
    }
    let lag = lab.db.cleared();
    let again = extra.save(names(129, 0), None).await;
    extra.drop_set(&again).await;
    lab.db.cleared();
    let after = lab.sample(&mut host, "heap");
    println!(
        "E release temp={temp} MiB={mib} cleanup_ms<={lag} rss_B={}/{} delta_heap_B={} HWM_B={}",
        before.rss,
        after.rss,
        after.heap.cast_signed() - before.heap.cast_signed(),
        high_water(&host)
    );
}

async fn threshold(lab: &Lab) {
    for mode in ["unsupported", "paired"] {
        let mut host = lab.engine(&limits(true), mode).await;
        let user = User::new(&lab.key, 1);
        let uri = user.save(names(128, 0), Some(1000)).await;
        assert_eq!(user.page(&uri).await["rows"].to_string().len(), CUT);
        assert_eq!(lab.db.pinned(), 0);
        if mode == "unsupported" {
            user.refusal(names(128, 1), None, "TEMP_UNSUPPORTED").await;
        }
        let before = lab.sample(&mut host, "heap");
        if mode == "unsupported" {
            for _ in 0..32 {
                user.refusal(names(128, 1), None, "TEMP_UNSUPPORTED").await;
            }
            assert_eq!(lab.db.pinned(), 0);
        } else {
            let over = user.save(names(128, 1), Some(1000)).await;
            assert_eq!(user.page(&over).await["rows"].to_string().len(), CUT + 1);
            assert_eq!(lab.db.pinned(), 1);
            user.drop_set(&over).await;
            lab.db.cleared();
        }
        assert_eq!(user.page(&uri).await["rows"].to_string().len(), CUT);
        let after = lab.sample(&mut host, "heap");
        println!(
            "E threshold {mode} 4097=memory 4098={} heap_B={}/{} leases={}",
            if mode == "unsupported" {
                "32xTEMP_UNSUPPORTED"
            } else {
                "spill"
            },
            before.heap,
            after.heap,
            lab.db.pinned()
        );
        // All remaining principal slots must still be free after aborted spills.
        for _ in 0..2 {
            user.save(names(1, 9999), None).await;
        }
        user.refusal(names(1, 9999), None, "QUOTA").await;
        user.drop_set(&uri).await;
    }
}

// Measure the marginal cost of another owner at fixed slot and row count.
// Reuse one HTTP pool on both sides so sockets do not scale with owners.
async fn skew(lab: &Lab, temp: bool) {
    let mut host = lab.engine(&limits(temp), "paired").await;
    let http = client();
    let users: Vec<_> = (1..=3)
        .map(|id| User {
            http: http.clone(),
            jwt: holder_token(&lab.key, id),
        })
        .collect();
    for user in &users {
        let uri = user.save(names(129, 0), None).await;
        user.drop_set(&uri).await;
    }
    lab.db.cleared();
    for owners in [3, 1] {
        let zero = lab.sample(&mut host, "heap");
        let mut held = vec![];
        for i in 0..3 {
            let user = &users[i % owners];
            held.push((user, user.save(names(129, 0), None).await));
        }
        let full = lab.sample(&mut host, "heap");
        let mut denied = 0;
        if owners == 1 {
            for _ in 3..100 {
                users[0].refusal(names(129, 0), None, "QUOTA").await;
                denied += 1;
            }
        }
        for (user, uri) in held {
            assert_eq!(user.page(&uri).await["rows"].as_array().unwrap().len(), 100);
            user.drop_set(&uri).await;
        }
        println!(
            "E skew temp={temp} owners={owners} admitted=3 QUOTA={denied} delta_heap_B={} cleanup_ms<={}",
            full.heap.cast_signed() - zero.heap.cast_signed(),
            lab.db.cleared()
        );
    }
}

pub(super) async fn check(lab: &Lab) {
    for temp in [false, true] {
        quotas(lab, temp).await;
        skew(lab, temp).await;
        for mib in [16, 64] {
            occupancy(lab, temp, mib).await;
        }
        for event in ["revoke", "publish"] {
            let mut host = lab.engine(&limits(temp), event).await;
            let user = User::new(&lab.key, 1);
            let uri = user.save(names(129, 0), None).await;
            let next = user.page(&uri).await["nextUri"].clone();
            assert!(next.is_string());
            lab.sample(&mut host, event);
            for u in [uri, next] {
                assert_eq!(user.read(&u).await.0["error"]["code"], -32602);
            }
            println!(
                "E temp={temp} {event} original/cursor=-32602 cleanup_ms<={}",
                lab.db.cleared()
            );
        }
    }
    threshold(lab).await;
}

pub(super) async fn connector(lab: &Lab) {
    // Move the engine limits out of the way. Exercise the same connector
    // through HTTP, one independently binding quota per launch.
    let mut config = limits(true);
    config["memoryThreshold"] = json!(2);
    for (limit, value, over) in connector_cases() {
        let caps = connector_limits(limit, value);
        let _connector = lab.connector(&caps).await;
        let _engine = lab.engine(&config, "paired").await;
        connector_cycle(lab, limit, over, Some(&lab.db)).await;
        println!(
            "E connector {limit}={value}+1 CAPACITY intact cleanup_ms<={}",
            lab.db.cleared()
        );
    }
    let mut caps = leases();
    caps["seconds"] = json!(3);
    let _connector = lab.connector(&caps).await;
    let _engine = lab.engine(&config, "paired").await;
    let a = User::new(&lab.key, 1);
    let uri = a.save(names(129, 0), None).await;
    let next = a.page(&uri).await["nextUri"].clone();
    for _ in 0..3 {
        sleep(Duration::from_secs(2)).await;
        assert_eq!(a.page(&next).await["rows"].as_array().unwrap().len(), 29);
    }
    sleep(Duration::from_millis(3100)).await;
    assert_eq!(a.read(&next).await.0["error"]["code"], -32602);
    assert_eq!(a.read(&uri).await.0["error"]["code"], -32602);
    println!(
        "E connector TTL=3 renewed=3 expired=-32602 cleanup_ms<={}",
        lab.db.cleared()
    );
}

async fn quota_cycle(lab: &Lab, temp: bool, db: Option<&Database>) {
    let u = User::new(&lab.key, 1);
    let max = u.save(names(1000, 0), Some(1000)).await;
    let p = u.page(&max).await;
    assert_eq!(p["rows"].as_array().unwrap().len(), 1000);
    assert_eq!(p["rows"].to_string().len(), SET);
    assert!(p["nextUri"].is_null());
    if let Some(db) = db {
        assert_eq!(db.pinned(), i64::from(temp));
    }
    u.refusal(names(1, 1004), None, "QUOTA").await;
    let last = u.save(names(1, 1003), Some(1)).await;
    assert_eq!(u.page(&last).await["rows"], json!([{"Name":"a"}]));
    let other = User::new(&lab.key, 2);
    for size in [0, 1001] {
        other.refusal(names(1, 0), Some(size), "PAGE_SIZE").await;
    }
    other.refusal(ids(1001), None, "TOO_LARGE").await;
    other.refusal(names(1, 1002), None, "TOO_LARGE").await;
    let wide = other.save(names(1, 1001), None).await;
    assert_eq!(other.page(&wide).await["rows"].to_string().len(), SET);
    other.drop_set(&wide).await;
    assert_eq!(u.page(&max).await, p);
    u.drop_set(&max).await;
    let rows = u.save(ids(1000), None).await;
    u.refusal(ids(1), None, "QUOTA").await;
    assert_eq!(u.page(&rows).await["rows"].as_array().unwrap().len(), 100);
    u.drop_set(&last).await;
    let empty = names(1, 9999);
    let a = u.save(empty.clone(), None).await;
    let b = u.save(empty.clone(), None).await;
    u.refusal(empty, None, "QUOTA").await;
    assert_eq!(u.page(&a).await["rows"], json!([]));
    for uri in [rows, a, b] {
        u.drop_set(&uri).await;
    }
}
fn connector_cases() -> [(&'static str, usize, Value); 5] {
    [
        ("leases", 2, names(1, 0)),
        ("rows", 128, names(129, 0)),
        ("bytes", 4097, names(128, 1)),
        ("total_rows", 256, names(129, 0)),
        ("total_bytes", 8194, names(128, 1)),
    ]
}
fn connector_limits(limit: &str, value: usize) -> Value {
    let mut caps = leases();
    caps["rows"] = json!(200);
    caps["bytes"] = json!(7000);
    caps[limit] = json!(value);
    caps
}
async fn connector_cycle(lab: &Lab, limit: &str, over: Value, db: Option<&Database>) {
    let a = User::new(&lab.key, 1);
    let b = User::new(&lab.key, 2);
    let first = a.save(names(128, 0), None).await;
    let p = a.page(&first).await;
    let second = if limit == "leases" {
        Some(b.save(names(128, 0), None).await)
    } else {
        None
    };
    b.refusal(over, None, "CAPACITY").await;
    assert_eq!(a.page(&first).await["rows"], p["rows"]);
    assert_eq!(
        a.page(&p["nextUri"]).await["rows"]
            .as_array()
            .unwrap()
            .len(),
        28
    );
    let second = match second {
        Some(uri) => uri,
        None => b.save(names(128, 0), None).await,
    };
    if let Some(db) = db {
        assert_eq!(db.pinned(), 2);
    }
    assert_eq!(b.page(&second).await["rows"], p["rows"]);
    a.drop_set(&first).await;
    b.drop_set(&second).await;
}

// Exercise the same boundaries under ordinary traffic. Leave SQL probes out of
// the timed interval. Preserve the at-limit snapshot across each refusal.
async fn boundary_pair(
    lab: &Lab,
    mix: &traffic::Mix,
    label: &str,
    config: &Value,
    cycle: impl AsyncFn(),
) {
    let mut runs = report::Runs::default();
    let control = format!("idle-{label}");
    let mode = if label == "unpaired" {
        "unsupported"
    } else {
        "paired"
    };
    let cap = usize::try_from(config["nodeBytes"].as_u64().unwrap()).unwrap();
    for round in 1..=4 {
        println!("E boundary={label} round={round}");
        for loaded in [round % 2 == 0, round % 2 != 0] {
            let mut host = lab.engine(config, mode).await;
            let mut ordinary = traffic::Cohort::open(mix, &lab.key, 100, false).await;
            ordinary.single(100).await;
            let private = async {
                if loaded {
                    sleep(Duration::from_millis(120)).await;
                    cycle().await;
                }
            };
            let seconds = if label == "expiry" { 4 } else { 1 };
            let (normal, ()) = tokio::join!(ordinary.step(500, seconds), private);
            assert_eq!(normal.shed, 0);
            host.check();
            let arm = if loaded { label } else { &control };
            let peak = high_water(&host);
            for (op, t) in ["graphql", "mcp"].into_iter().zip(normal.paths) {
                runs.add(arm, op, t, peak, cap);
            }
            println!();
            lab.db.cleared();
        }
    }
    runs.ordinary(&[(&control, label)]);
}

pub(super) async fn boundaries(lab: &Lab, mix: &traffic::Mix) {
    let mut connector = lab.connector(&leases()).await;
    for temp in [false, true] {
        let cfg = limits(temp);
        let label = if temp { "quotaC" } else { "quotaB" };
        boundary_pair(lab, mix, label, &cfg, async || {
            quota_cycle(lab, temp, None).await;
        })
        .await;
    }
    boundary_pair(lab, mix, "unpaired", &limits(true), async || {
        let user = User::new(&lab.key, 1);
        let cut = user.save(names(128, 0), Some(1000)).await;
        user.refusal(names(128, 1), None, "TEMP_UNSUPPORTED").await;
        assert_eq!(user.page(&cut).await["rows"].to_string().len(), CUT);
        user.drop_set(&cut).await;
    })
    .await;
    for (label, temp, mib, count) in [
        ("nodeB", false, 16, 6),
        ("nodeC", true, 16, 6),
        ("engineLeases", true, 64, 8),
    ] {
        let mut cfg = limits(temp);
        cfg["nodeBytes"] = json!(mib * MIB);
        boundary_pair(lab, mix, label, &cfg, async || {
            let mut held = vec![];
            for id in 0..count {
                let u = User::new(&lab.key, id);
                let uri = u.save(names(129, 0), None).await;
                held.push((u, uri));
            }
            User::new(&lab.key, count)
                .refusal(names(129, 0), None, "CAPACITY")
                .await;
            for (u, uri) in held {
                assert_eq!(u.page(&uri).await["rows"].as_array().unwrap().len(), 100);
                u.drop_set(&uri).await;
            }
        })
        .await;
    }
    connector.check();
    drop(connector);
    let mut cfg = limits(true);
    cfg["memoryThreshold"] = json!(2);
    for (limit, value, over) in connector_cases() {
        let mut connector = lab.connector(&connector_limits(limit, value)).await;
        boundary_pair(lab, mix, limit, &cfg, async || {
            connector_cycle(lab, limit, over.clone(), None).await;
        })
        .await;
        connector.check();
    }

    let mut caps = leases();
    caps["seconds"] = json!(3);
    let mut connector = lab.connector(&caps).await;
    boundary_pair(lab, mix, "expiry", &cfg, async || {
        let user = User::new(&lab.key, 1);
        let uri = user.save(names(129, 0), None).await;
        let next = user.page(&uri).await["nextUri"].clone();
        assert!(next.is_string());
        sleep(Duration::from_millis(3100)).await;
        for handle in [uri, next] {
            assert_eq!(user.read(&handle).await.0["error"]["code"], -32602);
        }
    })
    .await;
    connector.check();
}
