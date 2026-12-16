use super::*;
use execute::ndc::client::leases;
use metadata_resolve::data_connectors::NdcVersion;
use std::sync::Arc;

fn query(tool: &str, args: &Value) -> Value {
    json!({"tool":tool,"arguments":args})
}

async fn sweep(lab: &Lab, temp: bool) -> Vec<Value> {
    let mut conf = limits(temp);
    if temp {
        conf["memoryThreshold"] = json!(2);
    }
    let mut host = lab.engine(&conf, "paired").await;
    let u = User::new(&lab.key, 1);
    let mut snapshots = vec![];
    let mut narrow = names(128, 0);
    narrow["arguments"]["fields"] = json!(["TrackId_opendd"]);
    for (shape, args) in [
        ("empty", names(1, 9999)),
        ("one", names(1, 0)),
        ("wide", names(1, 1001)),
        ("ids", narrow),
        ("cut", names(128, 0)),
        ("over", names(128, 1)),
        ("max", names(1000, 0)),
        (
            "tracks",
            query(
                "query_tracks",
                &json!({"fields":["Name","TrackId_opendd","GenreId","AlbumId"],"limit":128,"order_by":[{"field":"TrackId_opendd","direction":"asc"}]}),
            ),
        ),
        (
            "albums",
            query(
                "query_albums",
                &json!({"fields":["AlbumId","Title"],"include":{"Artist":{"fields":["Name"]}},"limit":50,"order_by":[{"field":"AlbumId","direction":"asc"}]}),
            ),
        ),
        (
            "nested",
            query(
                "query_artist",
                &json!({"fields":["ArtistId"],"include":{"Albums":{"fields":["AlbumId","Title"]}},"limit":10,"order_by":[{"field":"ArtistId","direction":"asc"}]}),
            ),
        ),
    ] {
        let warm = u.save(args.clone(), Some(1000)).await;
        u.page(&warm).await;
        u.drop_set(&warm).await;
        lab.db.cleared();
        let zero = lab.sample(&mut host, "heap");
        let (created, save) = u.create(args, Some(1000)).await;
        let uri = handle(&created);
        let held = lab.sample(&mut host, "heap");
        let (r, read) = u.read(&uri).await;
        let rows = page(&r)["rows"].take();
        let seen = lab.sample(&mut host, "heap");
        let leases = lab.db.pinned();
        assert_eq!(leases, i64::from(temp && shape != "empty"));
        let db = lab.db.space();
        u.drop_set(&uri).await;
        let lag = lab.db.cleared();
        let done = lab.sample(&mut host, "heap");
        let n = rows.as_array().unwrap().len();
        println!(
            "E shape {temp} {shape} {n} {} {save}/{read} {}/{}/{}/{} {}/{}/{} {leases}/{db}/{lag}",
            rows.to_string().len(),
            held.heap.cast_signed() - zero.heap.cast_signed(),
            held.peak.saturating_sub(zero.heap),
            seen.peak.saturating_sub(held.heap),
            done.heap.cast_signed() - zero.heap.cast_signed(),
            zero.rss,
            high_water(&host),
            done.rss
        );
        snapshots.push(rows);
    }
    snapshots
}

async fn renewal(lab: &Lab) {
    let base = NDC.parse().unwrap();
    let caps = client()
        .get(format!("{NDC}/capabilities"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let source = leases::qualify(
        &[leases::Client::Postgres {
            base: &base,
            directory: lab.dir.path(),
        }],
        NdcVersion::V02,
        &caps,
    )
    .unwrap();
    let permit = Arc::new(tokio::sync::Semaphore::new(1))
        .try_acquire_owned()
        .unwrap();
    let lease = source
        .connector()
        .create(b"[1]", permit)
        .await
        .ok()
        .unwrap();
    let mut times = Vec::new();
    for i in 0..220 {
        lease.ordered_page(0..1, &mut [0; 8]).await.ok().unwrap();
        let start = Instant::now();
        lease.prepare_renewal().await.ok().unwrap()().ok().unwrap();
        if i >= 20 {
            times.push(ns(start));
        }
    }
    let t = Summary::from_samples(times).unwrap();
    lease.release();
    // The worker lives on this runtime. Keep driving it during the DB probe.
    let start = Instant::now();
    while lab.db.pinned() > 0 {
        assert!(start.elapsed().as_secs() < 3, "lease not reclaimed");
        sleep(Duration::from_millis(5)).await;
    }
    println!(
        "E renew prepare+signal n=200 {}/{} cleanup_ms<={}",
        t.p50,
        t.p99,
        start.elapsed().as_millis()
    );
}

async fn provider(lab: &Lab, temp: bool, mode: &str) {
    let _host = lab.engine(&limits(temp), mode).await;
    let u = User::new(&lab.key, 1);
    let uri = u.save(names(129, 0), None).await;
    let mut ordinary = vec![];
    let mut private = vec![];
    for i in 0..120 {
        let req = u
            .http
            .post(format!("{ENGINE}/graphql"))
            .bearer_auth(&u.jwt)
            .json(&json!({"query":"{ Track(limit: 1) { Name } }"}))
            .build()
            .unwrap();
        let start = Instant::now();
        let bytes = u
            .http
            .execute(req)
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .bytes()
            .await
            .unwrap();
        let elapsed = ns(start);
        let reply: Value = serde_json::from_slice(&bytes).unwrap();
        assert!(reply["data"]["Track"][0]["Name"].is_string());
        let (r, t) = u.read(&uri).await;
        assert_eq!(page(&r)["rows"].as_array().unwrap().len(), 100);
        if i >= 20 {
            ordinary.push(elapsed);
            private.push(t);
        }
    }
    u.drop_set(&uri).await;
    lab.db.cleared();
    let [g, p] = [ordinary, private].map(|v| Summary::from_samples(v).unwrap());
    println!(
        "E {mode} temp={temp} n=100 graphql={}/{} page={}/{}",
        g.p50, g.p99, p.p50, p.p99
    );
}

pub(super) async fn run(lab: &Lab) {
    let memory = sweep(lab, false).await;
    let postgres = sweep(lab, true).await;
    assert!(memory == postgres, "adapter results differ");
    renewal(lab).await;
    for temp in [false, true] {
        for mode in ["file", "audit"] {
            provider(lab, temp, mode).await;
        }
    }
}
