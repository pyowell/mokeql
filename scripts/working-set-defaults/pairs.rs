use super::*;
use traffic::{Cohort, Mix};

const PAIRS: [(&str, &str); 7] = [
    ("base", "repeat"),
    ("base", "head"),
    ("idleB", "B"),
    ("idleC", "C"),
    ("idleB16", "B16"),
    ("idleC16", "C16"),
    ("B", "C"),
];

async fn cycle(user: &User, max: &(User, Value)) -> [u64; 6] {
    let (saved, create) = user.create(names(129, 0), None).await;
    let uri = handle(&saved);
    let (first, first_ns) = user.read(&uri).await;
    let p = page(&first);
    assert_eq!(p["rows"].as_array().unwrap().len(), 100);
    let (next, next_ns) = user.read(&p["nextUri"]).await;
    assert_eq!(page(&next)["rows"].as_array().unwrap().len(), 29);
    let (retry, retry_ns) = user.read(&p["nextUri"]).await;
    assert_eq!(page(&next), page(&retry));
    let (full, max_ns) = max.0.read(&max.1).await;
    assert_eq!(page(&full)["rows"].as_array().unwrap().len(), 1000);
    [
        create,
        first_ns,
        next_ns,
        retry_ns,
        max_ns,
        user.drop_set(&uri).await,
    ]
}

async fn private(key: &str, max: &(User, Value)) -> [Vec<u64>; 6] {
    let user = User::new(key, 100);
    let mut samples = std::array::from_fn(|_| Vec::new());
    let start = Instant::now();
    for i in 0..16 {
        tokio::time::sleep_until((start + Duration::from_millis(125 * i)).into()).await;
        for (column, sample) in samples.iter_mut().zip(cycle(&user, max).await) {
            column.push(sample);
        }
    }
    samples
}

async fn arm(lab: &Lab, mix: &Mix, name: &str, results: &mut report::Runs) {
    let stock = matches!(name, "base" | "repeat" | "head");
    let loaded = !stock && !name.starts_with("idle");
    let temp = name.contains('C');
    let small = name.ends_with("16");
    let cap = if stock {
        0
    } else if small {
        16 * MIB
    } else {
        64 * MIB
    };
    let mut config = limits(temp);
    config["nodeBytes"] = json!(cap);
    let mut host = if stock {
        lab.stock(name).await
    } else {
        lab.engine(&config, "paired").await
    };
    let mut cohort = Cohort::open(mix, &lab.key, 100, false).await;
    cohort.single(100).await;
    let mut held = vec![];
    if loaded {
        let count = if small { 5 } else { 7 };
        for i in 1..=count {
            let user = User::new(&lab.key, i);
            let uri = user.save(names(1000, 0), Some(1000)).await;
            held.push((user, uri));
        }
        assert_eq!(
            lab.db.pinned(),
            if temp {
                i64::try_from(count).unwrap()
            } else {
                0
            }
        );
    }
    let privates = async {
        if loaded {
            Some(private(&lab.key, &held[0]).await)
        } else {
            None
        }
    };
    let (normal, times) = tokio::join!(cohort.step(500, 2), privates);
    host.check();
    assert_eq!(normal.shed, 0);
    let peak = high_water(&host);
    for (op, t) in ["graphql", "mcp"].into_iter().zip(normal.paths) {
        results.add(name, op, t, peak, cap);
    }
    results.add(name, "lag", normal.lag, peak, cap);
    if let Some(times) = times {
        for (op, t) in ["save", "first", "next", "retry", "max", "drop"]
            .into_iter()
            .zip(times)
        {
            results.add(name, op, t, peak, cap);
        }
    }
    println!();
    for (user, uri) in held {
        user.drop_set(&uri).await;
    }
    if loaded {
        lab.db.cleared();
    }
}

pub(super) async fn run(lab: &Lab, mix: &Mix) {
    let mut runs = report::Runs::default();
    let mut arms = [
        "base", "repeat", "head", "idleB", "B", "idleC", "C", "idleB16", "B16", "idleC16", "C16",
    ];
    for round in 1..=6 {
        println!("E round={round}");
        for name in arms {
            arm(lab, mix, name, &mut runs).await;
        }
        arms.reverse();
        if round % 2 == 0 {
            arms.rotate_left(3);
        }
    }
    runs.tables(&PAIRS);
}
