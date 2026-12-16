//! Short screen at the H2a floor. Never label a failed floor as rated capacity.
use super::*;
use std::fmt::Write as _;
use traffic::{Cohort, Mix, Samples};
const N: usize = 50_000;

fn result(s: Samples) -> (Summary, usize, u64) {
    let times = s.paths.into_iter().flatten().collect();
    let t = Summary::from_samples(times).expect("no successful requests");
    (t, s.shed, Summary::from_samples(s.lag).map_or(0, |l| l.p99))
}

async fn idle(lab: &Lab, host: &mut Process) -> Reading {
    sleep(Duration::from_secs(5)).await;
    lab.sample(host, "heap")
}

pub(super) async fn run(lab: &Lab, mix: &Mix) {
    let mut memory = String::from(
        "| Protocol | Held | RSS B/session | Heap B/session | TCP MiB | 500k marginal + fixed GiB* | Peak MiB | Free MiB* |\n|---|---|---:|---:|---:|---:|---:|---:|\n",
    );
    let mut times = String::from(
        "| Protocol | Held | Offered/s | n | p50/p99 µs | × single | × light | Shed | Lag p99 µs |\n|---|---|---:|---:|---:|---:|---:|---:|---:|\n",
    );
    for (protocol, order) in [("H1", ["zero", "B", "C"]), ("H2", ["C", "B", "zero"])] {
        for arm in order {
            let h2 = protocol == "H2";
            let config = limits(arm == "C");
            let mut host = lab.engine(&config, "paired").await;
            let mut held = vec![];
            if arm != "zero" {
                // Fill until the first capacity error. Keep every successful
                // snapshot, including its owner and tags, across all readings.
                for id in 1..=100 {
                    let u = User::new(&lab.key, id);
                    let (r, _) = u.create(names(1000, 0), Some(1000)).await;
                    if r["result"]["isError"] == true {
                        refused(&r, "CAPACITY");
                        break;
                    }
                    held.push((u, handle(&r)));
                }
                assert!((1..100).contains(&held.len()));
            }
            let label = format!("{arm} {}", held.len());
            let leases = lab.db.pinned();
            assert_eq!(
                leases,
                if arm == "C" {
                    i64::try_from(held.len()).unwrap()
                } else {
                    0
                }
            );
            let single = {
                let mut warm = Cohort::open(mix, &lab.key, 1, h2).await;
                warm.single(200).await;
                result(warm.single(1000).await).0
            };
            // Close the private clients too. A handle needs no open socket.
            for (user, _) in &mut held {
                user.http = client();
            }
            let zero = idle(lab, &mut host).await;
            let mut sessions = Cohort::open(mix, &lab.key, N, h2).await;
            let before = idle(lab, &mut host).await;
            sessions.assert_connected(N);
            let mut light = single;
            println!(
                "E {protocol} {label} single 1000 {}/{} leases={leases}",
                single.p50, single.p99
            );
            for rate in [500, 5000, 7500, 10000, 2500] {
                let (s, shed, lag) = result(sessions.step(rate, 3).await);
                if rate == 500 {
                    light = s;
                }
                let ratio = |base: Summary| {
                    format!(
                        "{:.2}/{:.2}",
                        s.p50 as f64 / base.p50 as f64,
                        s.p99 as f64 / base.p99 as f64
                    )
                };
                let rss = memory::read(host.0.id(), 0.).unwrap().rss_bytes;
                println!(
                    "E {protocol} {label} {rate} {} {}/{} {shed} {lag} {rss}",
                    s.count, s.p50, s.p99
                );
                writeln!(
                    times,
                    "| {protocol} | {label} | {rate} | {} | {}/{} | {} | {} | {shed} | {} |",
                    s.count,
                    s.p50 / 1000,
                    s.p99 / 1000,
                    ratio(single),
                    ratio(light),
                    lag / 1000
                )
                .unwrap();
            }
            let after = idle(lab, &mut host).await;
            sessions.assert_connected(N);
            let peak = high_water(&host);
            let delta = |a: u64, b: u64| (b as f64 - a as f64) / N as f64;
            let rss = [&before, &after].map(|s| delta(zero.rss, s.rss));
            let heap = [&before, &after].map(|s| delta(zero.heap, s.heap));
            let projected = rss[0].max(rss[1]) * 500_000. / (1024. * MIB as f64);
            let fixed = 10. * (zero.rss as f64 + (64 * MIB) as f64) / (1024. * MIB as f64);
            let mut tcp = Vec::new();
            for r in [&zero, &before, &after] {
                println!(
                    "E {protocol} {label} rss/heap/peak/tcp {}/{}/{}/{} HWM={peak}",
                    r.rss, r.heap, r.peak, r.sockets
                );
                tcp.push((r.sockets / MIB as u64).to_string());
            }
            let peak = peak.div_ceil(MIB as u64);
            writeln!(memory,"| {protocol} | {label} | {:.0}/{:.0} | {:.0}/{:.0} | {} | {projected:.2} + {fixed:.2} | {peak} | {} |",rss[0],rss[1],heap[0],heap[1],tcp.join("/"),16384-64-peak).unwrap();
            assert_eq!(lab.db.pinned(), leases);
            for (user, uri) in held {
                assert_eq!(
                    user.page(&uri).await["rows"].as_array().unwrap().len(),
                    1000
                );
                user.drop_set(&uri).await;
            }
            lab.db.cleared();
            drop(sessions);
        }
    }
    println!("\n{memory}\n{times}");
}
