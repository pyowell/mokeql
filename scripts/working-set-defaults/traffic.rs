//! The existing signed open-loop JWTs omit the issuer working sets require.
//! Reuse its session, draw, arrival and response rules with issuer-bound
//! credentials and one connection per subject, retaining both path samples.
use super::*;
use axum::{body::Body, http::Request};
use futures_util::{StreamExt as _, stream};
use http_body_util::BodyExt as _;
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use latency_harness::{draw, load, open_loop::Rng, sessions::Sessions, workload::Kind};
use tokio::net::TcpSocket;

pub(super) struct Mix {
    work: Workload,
    sessions: Sessions,
    twins: Vec<Value>,
}
impl Mix {
    pub fn new() -> Self {
        let work: Workload = serde_json::from_str(include_str!(
            "../../crates/latency-harness/workloads/fleet.json"
        ))
        .unwrap();
        let sessions = Sessions::new(work.open_loop.as_ref().unwrap(), SEED);
        let twins: Workload = serde_json::from_str(include_str!(
            "../../crates/latency-harness/workloads/mcp_twins.json"
        ))
        .unwrap();
        Self {
            work,
            sessions,
            twins: twins.requests.into_iter().filter_map(|r| r.body).collect(),
        }
    }
    fn request(&self, index: usize, jwt: &str) -> (Request<Body>, usize) {
        let path = usize::from(index % 5 == 4);
        let turn = index / 5;
        let twin = turn % 4;
        let op = if path == 0 {
            (turn * 4 + index % 5) % 5
        } else {
            [0, 1, 2, 4][twin]
        };
        let query = &self.work.requests[op];
        let seq = if path == 0 {
            (turn * 4 + index % 5) / 5
        } else {
            turn / 4
        };
        let vars =
            draw::variables(query, &draw::draw(&self.work, op, seq as u64, path as u64)).unwrap();
        let mut builder = Request::post(if path == 0 { "/graphql" } else { "/mcp" })
            .header("host", "127.0.0.1:13000")
            .header("authorization", jwt)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream");
        let body = if path == 0 {
            json!({"query":query.query,"variables":vars,"operationName":query.operation_name})
        } else {
            let mut body = self.twins[twin].clone();
            if let Some(id) = vars.get("albumId") {
                body["params"]["arguments"]["album_id"] = id.clone();
            } else {
                body["params"]["arguments"]["offset"] = vars["offset"].clone();
            }
            builder = builder
                .header("Mcp-Method", "tools/call")
                .header("MCP-Protocol-Version", "2026-07-28")
                .header("Mcp-Name", body["params"]["name"].as_str().unwrap());
            body
        };
        (builder.body(Body::from(body.to_string())).unwrap(), path)
    }
}

enum Sender {
    H1(http1::SendRequest<Body>),
    H2(http2::SendRequest<Body>),
}
struct Session {
    jwt: String,
    send: Sender,
}
impl Session {
    async fn open(mix: &Mix, key: &str, id: usize, h2: bool) -> Self {
        let user = mix.sessions.user(id as u64);
        let jwt = format!(
            "Bearer {}",
            token(key, &user.name, &user.role, json!(user.session_variables))
        );
        let socket = TcpSocket::new_v4().unwrap();
        socket
            .bind(format!("127.0.0.{}:0", 2 + id % 8).parse().unwrap())
            .expect("infrastructure: source port");
        let tcp = socket
            .connect("127.0.0.1:13000".parse().unwrap())
            .await
            .expect("infrastructure: connect");
        tcp.set_nodelay(true).unwrap();
        let io = TokioIo::new(tcp);
        let send = if h2 {
            let (tx, conn) = http2::handshake(TokioExecutor::new(), io).await.unwrap();
            tokio::spawn(conn);
            Sender::H2(tx)
        } else {
            let (tx, conn) = http1::handshake(io).await.unwrap();
            tokio::spawn(conn);
            Sender::H1(tx)
        };
        Self { jwt, send }
    }
    async fn one(&mut self, mix: &Mix, index: usize, at: Option<Instant>, samples: &mut Samples) {
        let (mut req, path) = mix.request(index, &self.jwt);
        if matches!(self.send, Sender::H2(_)) {
            *req.uri_mut() = format!("{ENGINE}{}", req.uri()).parse().unwrap();
        }
        if let Some(at) = at {
            tokio::time::sleep_until(at.into()).await;
        }
        let start = Instant::now();
        let result = match &mut self.send {
            Sender::H1(sender) => {
                sender.ready().await.expect("HTTP sender closed");
                sender.send_request(req).await
            }
            Sender::H2(sender) => {
                sender.ready().await.expect("HTTP sender closed");
                sender.send_request(req).await
            }
        }
        .expect("transport failure during load");
        let status = result.status();
        let bytes = result.into_body().collect().await.unwrap().to_bytes();
        let elapsed = ns(at.unwrap_or(start));
        let kind = if path == 0 { Kind::Graphql } else { Kind::Mcp };
        if status == 503 {
            samples.shed += 1;
            return;
        }
        if let Some(error) = load::response_error(kind, status, &bytes) {
            panic!("{path} request {}: {error}", index % 20);
        }
        samples.paths[path].push(elapsed);
        if let Some(at) = at {
            samples.lag.push(
                start
                    .saturating_duration_since(at)
                    .as_nanos()
                    .try_into()
                    .unwrap(),
            );
        }
    }
}

#[derive(Default)]
pub(super) struct Samples {
    pub paths: [Vec<u64>; 2],
    pub lag: Vec<u64>,
    pub shed: usize,
}
pub(super) struct Cohort<'a> {
    clients: Vec<Session>,
    mix: &'a Mix,
}
impl<'a> Cohort<'a> {
    pub async fn open(mix: &'a Mix, key: &str, n: usize, h2: bool) -> Self {
        let clients = stream::iter(0..n)
            .map(|id| async move {
                let mut c = Session::open(mix, key, id, h2).await;
                let mut warm = Samples::default();
                c.one(mix, id, None, &mut warm).await;
                assert_eq!(warm.shed, 0, "warm-up shed");
                c
            })
            .buffered(24)
            .collect()
            .await;
        Self { clients, mix }
    }
    pub fn assert_connected(&self, n: usize) {
        let open = self
            .clients
            .iter()
            .filter(|c| match &c.send {
                Sender::H1(sender) => !sender.is_closed(),
                Sender::H2(sender) => !sender.is_closed(),
            })
            .count();
        assert_eq!(open, n, "lost connections invalidate idle readings");
    }
    pub async fn single(&mut self, n: usize) -> Samples {
        let mut samples = Samples::default();
        for i in 0..n {
            self.clients[0].one(self.mix, i, None, &mut samples).await;
        }
        assert_eq!(samples.shed, 0);
        samples
    }
    pub async fn step(&mut self, rps: usize, seconds: u64) -> Samples {
        let n = self.clients.len();
        let mut events = Vec::new();
        for i in 0..n {
            let mut rng = Rng::new(SEED, i as u64);
            for t in latency_harness::open_loop::arrivals(
                &mut rng,
                rps as f64 / n as f64,
                Duration::ZERO,
                Duration::from_secs(seconds),
            ) {
                events.push((t, i));
            }
        }
        events.sort_unstable();
        let mut schedules = vec![vec![]; n];
        for (index, (t, id)) in events.into_iter().enumerate() {
            schedules[id].push((index, t));
        }
        let start = Instant::now() + Duration::from_millis(50);
        let mix = self.mix;
        let mut pending = stream::iter(
            self.clients
                .iter_mut()
                .zip(schedules)
                .filter(|(_, s)| !s.is_empty()),
        )
        .map(|(client, schedule)| async move {
            let mut samples = Samples::default();
            for (index, t) in schedule {
                client.one(mix, index, Some(start + t), &mut samples).await;
            }
            samples
        })
        .buffer_unordered(n);
        let mut all = Samples::default();
        while let Some(part) = pending.next().await {
            for (x, y) in all.paths.iter_mut().zip(part.paths) {
                x.extend(y);
            }
            all.lag.extend(part.lag);
            all.shed += part.shed;
        }
        all
    }
}
