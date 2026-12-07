# As built: what a request sent by id saves (#81)

Under [ADR 0019: persisted queries by hash](../../0019-persisted-queries-by-hash.md). Ticket: [#81](https://github.com/pyowell/mokeql/issues/81). The ADR's table "What a persisted query still saves once the tier 1 caches are on" gives the median of the three runs below. The 257 B row has two runs, so its figures are their mean.

This ticket built no engine code. To size what an id saves once ADR 0015's normalized-query cache hits, it ran one throwaway program. The program is not in the workspace, so nothing builds or gates it. Its source is given in full below, so the numbers can be checked again.

## What it measures

For query text of five lengths (257 B, 1.1, 4.1, 16 and 64 KiB), the program times each step that carries the text, once for a request sent as text and once for the same request sent by id. The text is indented and built from fragments, as client tooling writes it.

| Column | Step |
|---|---|
| `decode_text_ns`, `decode_id_ns` | `serde_json::from_slice` of the request body. Text goes into `RawRequest`'s shape. The id goes into the shape with `query` optional and `extensions.persistedQuery`, and its hex is decoded to 32 bytes. |
| `encode_text_ns`, `encode_id_ns` | `serde_json::to_vec` of the body: a client's work. The harness does this once, up front. |
| `attr_clone_ns` | Cloning the text, as `set_request_metadata_attributes` does for `request.graphql_query`. |
| `hit_text_ns`, `hit_id_ns` | Building ADR 0015's tagged, length-prefixed normalized-query key (role, operation name, text or 32-byte digest, variables) and a hit in a moka `=0.12.16` `sync` cache that holds 500 other entries. |
| `store_get_ns` | A hit in the persisted-query store, digest to `Arc<str>`. |
| `sha256_ns` | SHA-256 of the text: the registration check. |
| `tcp_text_ns`, `tcp_id_ns` | Over loopback TCP with `TCP_NODELAY`: write the body and read a one-byte reply. The difference between the two is the cost of carrying the text. |

Each figure is the median of 31 batches of 2,000 iterations, after one warm-up batch.

## How it was run

On one boat `default` sandbox (Linux, x86_64), built with Rust 1.94.1 in release mode, with serde_json 1 (`preserve_order`, as the workspace uses), moka `=0.12.16`, sha2 0.10 and hex 0.4. It ran three times, pinned to two cores with `taskset -c 2,3`. The sandbox was deleted afterwards. These are micro-timings on one machine, so they give the size and the per-KiB slope, not a benchmark result. The harness run in #90 is what judges the build.

## Results

The `size_bytes` column is the text's length in bytes. All times are in ns.

```text
size_bytes,body_text_bytes,body_id_bytes,decode_text_ns,decode_id_ns,encode_text_ns,encode_id_ns,attr_clone_ns,hit_text_ns,hit_id_ns,store_get_ns,sha256_ns,tcp_text_ns,tcp_id_ns
# run 1 (its 257-byte row was cut off when the output was captured)
1163,1343,185,958,260,652,208,31,280,120,96,476,9767,9546
4200,4680,185,2577,258,1972,206,48,666,118,93,1587,10255,9951
16520,18215,185,9266,269,7263,216,85,2243,122,95,6256,10471,9649
65633,72143,185,34159,301,28611,205,544,8849,119,94,24499,14146,9649
# run 2
257,347,185,301,238,192,196,8,148,118,94,129,9651,9329
1163,1343,185,927,256,628,209,39,281,118,93,465,9375,9393
4200,4680,185,2739,270,2079,216,51,698,121,95,1585,9715,9144
16520,18215,185,8769,258,6977,204,83,2212,115,92,6143,10138,9138
65633,72143,185,33287,256,26848,209,542,8815,119,93,24378,13469,9195
# run 3
257,347,185,291,232,158,189,8,145,116,92,127,9134,9162
1163,1343,185,917,253,630,204,39,273,115,92,460,9224,9072
4200,4680,185,2577,263,1930,203,58,657,116,92,1571,9530,9146
16520,18215,185,8842,257,7191,206,84,2245,117,93,6185,10382,9383
65633,72143,185,34242,261,27242,205,538,8743,115,92,24314,13703,9184
```

## What the numbers say

1. **Decoding** is the largest saving. It runs at about 0.52 µs per KiB of text, because serde_json scans the string for escapes (newlines in indented text) and copies it into an owned `String`. An id body decodes in 0.24 to 0.30 µs, whatever the text's length.
2. **The normalized-query key** costs about 0.13 µs per KiB with the text in it. That is the copy into the key, moka's hash and the byte compare on a hit. With the digest in it, it costs 0.12 µs flat. This is the part that keying an id straight to the normalized operation keeps. Going through the text would give it up.
3. **Carrying the bytes over loopback** costs about 0.07 µs per KiB. Under 4 KiB it is lost in the noise of a 9 µs round trip.
4. **The span attribute clone** is small (0.5 µs at 64 KiB), but it is paid on every request, sampled or not.
5. **A client's encode** costs about 0.41 µs per KiB. It is on the client-observed path for real clients, but not in the harness, which encodes once.
6. **The store lookup** costs 0.09 µs, and registration's SHA-256 costs 0.38 µs per KiB. Both are paid only on a normalized-query miss or a registration.

Together, an id saves about 0.7 µs per KiB of text in the engine and on loopback, and about 1.1 µs per KiB counting a real client's encode. For chinook's 59 to 148-byte queries it saves nothing measurable.

## The program

`Cargo.toml`:

```toml
[package]
name = "pq-measure"
version = "0.1.0"
edition = "2024"
publish = false

[dependencies]
serde = { version = "1", features = ["derive", "rc"] }
serde_json = { version = "1", features = ["preserve_order"] }
moka = { version = "=0.12.16", default-features = false, features = ["sync"] }
sha2 = "0.10"
hex = "0.4"

[profile.release]
debug = false
```

`src/main.rs`:

```rust
//! Throwaway measurement for the persisted-query ADR (#81): what a request sent
//! by id saves over the same request sent as text once the tier 1 caches hit.
use std::collections::BTreeMap;
use std::hint::black_box;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct RawRequest {
    operation_name: Option<String>,
    query: String,
    variables: Option<BTreeMap<String, serde_json::Value>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct PqBody {
    operation_name: Option<String>,
    query: Option<String>,
    variables: Option<BTreeMap<String, serde_json::Value>>,
    extensions: Option<Ext>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ext {
    persisted_query: Option<Pq>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct Pq {
    version: u8,
    sha256_hash: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OutText<'a> {
    operation_name: &'a str,
    query: &'a str,
    variables: &'a serde_json::Value,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct OutId<'a> {
    operation_name: &'a str,
    variables: &'a serde_json::Value,
    extensions: serde_json::Value,
}

fn query_text(target: usize) -> String {
    // Indented, multi-line text with fragments, as client tooling sends it.
    let mut s = String::from("query TracksByAlbum($albumId: Int!) {\n  Track(where: {AlbumId: {_eq_opendd: $albumId}}) {\n    ...F0\n  }\n}\n");
    let mut i = 0;
    while s.len() < target {
        s.push_str(&format!(
            "\nfragment F{i} on Track {{\n  TrackId_opendd\n  Name\n  AlbumId\n  GenreId\n  Composer\n  Milliseconds\n  Bytes\n  UnitPrice\n  Genre {{\n    GenreId\n    Name\n  }}\n}}\n"
        ));
        i += 1;
    }
    s
}

/// Tagged, length-prefixed key as ADR 0015 describes (simplified: the parts are
/// bytes, the variables their JSON).
fn key(parts: &[&[u8]]) -> Vec<u8> {
    let len: usize = parts.iter().map(|p| p.len() + 9).sum();
    let mut k = Vec::with_capacity(len);
    for (t, p) in parts.iter().enumerate() {
        k.push(t as u8);
        k.extend_from_slice(&(p.len() as u64).to_le_bytes());
        k.extend_from_slice(p);
    }
    k
}

fn median_ns(mut f: impl FnMut()) -> f64 {
    let iters = 2000u32;
    for _ in 0..iters {
        f();
    }
    let mut v: Vec<f64> = (0..31)
        .map(|_| {
            let t = Instant::now();
            for _ in 0..iters {
                f();
            }
            t.elapsed().as_nanos() as f64 / f64::from(iters)
        })
        .collect();
    v.sort_by(|a, b| a.partial_cmp(b).unwrap());
    v[v.len() / 2]
}

fn tcp_ns(n: usize) -> f64 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let h = std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        s.set_nodelay(true).unwrap();
        let mut len = [0u8; 8];
        let mut buf = vec![0u8; 1 << 20];
        loop {
            if s.read_exact(&mut len).is_err() {
                return;
            }
            let n = u64::from_le_bytes(len) as usize;
            if n == 0 {
                return;
            }
            s.read_exact(&mut buf[..n]).unwrap();
            s.write_all(&[1]).unwrap();
        }
    });
    let mut c = TcpStream::connect(addr).unwrap();
    c.set_nodelay(true).unwrap();
    let msg: Vec<u8> = (n as u64)
        .to_le_bytes()
        .into_iter()
        .chain(std::iter::repeat_n(b'x', n))
        .collect();
    let mut ack = [0u8; 1];
    let r = median_ns(|| {
        c.write_all(&msg).unwrap();
        c.read_exact(&mut ack).unwrap();
    });
    c.write_all(&0u64.to_le_bytes()).unwrap();
    h.join().unwrap();
    r
}

fn main() {
    let vars = serde_json::json!({"albumId": 3});
    let role = b"artist".as_slice();
    let op = b"TracksByAlbum".as_slice();
    println!(
        "size_bytes,body_text_bytes,body_id_bytes,decode_text_ns,decode_id_ns,encode_text_ns,encode_id_ns,attr_clone_ns,hit_text_ns,hit_id_ns,store_get_ns,sha256_ns,tcp_text_ns,tcp_id_ns"
    );
    for target in [150usize, 1024, 4096, 16384, 65536] {
        let q = query_text(target);
        let digest: [u8; 32] = Sha256::digest(q.as_bytes()).into();
        let hexd = hex::encode(digest);
        let ext = serde_json::json!({"persistedQuery": {"version": 1, "sha256Hash": hexd}});
        let body_text = serde_json::to_vec(&OutText { operation_name: "TracksByAlbum", query: &q, variables: &vars }).unwrap();
        let body_id = serde_json::to_vec(&OutId { operation_name: "TracksByAlbum", variables: &vars, extensions: ext.clone() }).unwrap();
        let vars_bytes = serde_json::to_vec(&vars).unwrap();

        let decode_text = median_ns(|| {
            let r: RawRequest = serde_json::from_slice(black_box(&body_text)).unwrap();
            black_box(r);
        });
        let decode_id = median_ns(|| {
            let r: PqBody = serde_json::from_slice(black_box(&body_id)).unwrap();
            let h = r.extensions.unwrap().persisted_query.unwrap().sha256_hash;
            let mut d = [0u8; 32];
            hex::decode_to_slice(&h, &mut d).unwrap();
            black_box((r.variables, d));
        });
        let encode_text = median_ns(|| {
            black_box(serde_json::to_vec(&OutText { operation_name: "TracksByAlbum", query: black_box(&q), variables: &vars }).unwrap());
        });
        let encode_id = median_ns(|| {
            black_box(serde_json::to_vec(&OutId { operation_name: "TracksByAlbum", variables: &vars, extensions: black_box(&ext).clone() }).unwrap());
        });
        let attr_clone = median_ns(|| {
            black_box(black_box(&q).clone());
        });

        // Normalized-query cache hit: text key vs id key, both in one cache
        // with other entries, as moka holds them.
        let cache: moka::sync::Cache<Vec<u8>, Arc<u64>> = moka::sync::Cache::builder()
            .max_capacity(64 << 20)
            .weigher(|k: &Vec<u8>, _v| k.len() as u32)
            .build();
        for i in 0..500u64 {
            cache.insert(key(&[role, op, format!("other{i}").as_bytes(), &vars_bytes]), Arc::new(i));
        }
        cache.insert(key(&[role, op, q.as_bytes(), &vars_bytes]), Arc::new(1));
        cache.insert(key(&[role, op, &digest, &vars_bytes]), Arc::new(2));
        let hit_text = median_ns(|| {
            let k = key(&[role, op, black_box(q.as_bytes()), &vars_bytes]);
            black_box(cache.get(&k).unwrap());
        });
        let hit_id = median_ns(|| {
            let k = key(&[role, op, black_box(&digest), &vars_bytes]);
            black_box(cache.get(&k).unwrap());
        });
        let store: moka::sync::Cache<[u8; 32], Arc<str>> = moka::sync::Cache::builder()
            .max_capacity(16 << 20)
            .weigher(|_k, v: &Arc<str>| (v.len() + 32) as u32)
            .build();
        store.insert(digest, Arc::from(q.as_str()));
        let store_get = median_ns(|| {
            black_box(store.get(black_box(&digest)).unwrap());
        });
        let sha = median_ns(|| {
            black_box(Sha256::digest(black_box(q.as_bytes())));
        });
        let tcp_text = tcp_ns(body_text.len());
        let tcp_id = tcp_ns(body_id.len());
        println!(
            "{},{},{},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0},{:.0}",
            q.len(), body_text.len(), body_id.len(), decode_text, decode_id, encode_text, encode_id,
            attr_clone, hit_text, hit_id, store_get, sha, tcp_text, tcp_id
        );
    }
}
```
