//! Ordered, single-pass client lists for the on-demand Invoice measurements.

#[derive(Clone, Copy, Debug, clap::ValueEnum, serde::Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Probe {
    Replay,
    McpPlain,
    McpHit,
    McpMiss,
    GraphqlPlain,
    GraphqlHit,
    GraphqlMiss,
}

use super::{Replay, Request};
use crate::workload::{self, Phase, User, Workload};
use anyhow::{Context, ensure};
use serde_json::{Value, json};

impl Probe {
    fn lists(self, replay: &Replay, clients: usize) -> anyhow::Result<Vec<Workload>> {
        ensure!(matches!(clients, 1 | 8), "expected 1 or 8 clients");
        if !matches!(self, Self::Replay) {
            let count = 1600 / clients;
            return (0..clients)
                .map(|i| self.invoice(replay, i, count, 16 + i * count))
                .collect();
        }
        let mut lists: Vec<Workload> = (0..clients).map(|_| empty(replay)).collect();
        for index in 0..replay.sessions {
            let list = &mut lists[index as usize % clients];
            let (_, user, steps) = replay.session(index);
            for step in steps {
                let label = &step.request;
                let id = list.requests.len() + 1;
                list.requests
                    .push(mcp(&replay.requests[label], label, &user, id)?);
            }
            list.users.push(user);
        }
        for list in &mut lists {
            ensure!(!list.requests.is_empty(), "empty worker list");
            list.measure = Phase::Requests(list.requests.len() as u64);
        }
        Ok(lists)
    }

    fn warm_list(self, replay: &Replay) -> anyhow::Result<Workload> {
        self.invoice(replay, 0, 16, 0)
    }

    fn invoice(
        self,
        replay: &Replay,
        worker: usize,
        count: usize,
        offset: usize,
    ) -> anyhow::Result<Workload> {
        ensure!(
            replay.users.len() == 4,
            "Invoice probes require four profiles"
        );
        let mut list = empty(replay);
        list.users.clone_from(&replay.users);
        list.measure = Phase::Requests(count as u64);
        for j in 0..count {
            let label = ["lookup", "first", "next", "count"][(j + worker) % 4];
            let user = &list.users[(j / 4 + worker) % 4];
            let call = replay
                .requests
                .get(label)
                .context("expected Invoice fixture")?;
            let Request::Call { twin, .. } = call else {
                anyhow::bail!("expected tool {label}")
            };
            let id = offset + j + 1;
            let mut request = match self {
                Self::GraphqlPlain | Self::GraphqlHit | Self::GraphqlMiss => {
                    serde_json::from_value(json!({
                        "name":label, "user":user.name, "endpoint":"/graphql", "query":twin
                    }))?
                }
                _ => mcp(call, label, user, id)?,
            };
            let sample = if matches!(self, Self::GraphqlMiss | Self::McpMiss) {
                id
            } else {
                0
            };
            request
                .headers
                .insert("x-mokeql-sample".into(), format!("{sample:08}"));
            list.requests.push(request);
        }
        Ok(list)
    }
}

fn empty(replay: &Replay) -> Workload {
    Workload {
        name: "ordered".into(),
        description: String::new(),
        endpoint: "/mcp".into(),
        requests: Vec::new(),
        users: Vec::new(),
        jwt: Some(replay.jwt.clone()),
        warmup: Phase::Requests(0),
        measure: Phase::Requests(0),
        seed: replay.seed,
        profiles: vec![],
        stack: None,
        open_loop: None,
        order: workload::Order::Rotation,
    }
}

// List entries are individual sendings. Their labels repeat so samples
// can be pooled by operation after the single pass through load::run.
fn mcp(
    request: &Request,
    label: &str,
    user: &User,
    id: usize,
) -> anyhow::Result<workload::Request> {
    let (method, params) = request.wire();
    let mut headers = json!({"MCP-Protocol-Version":"2026-07-28", "Mcp-Method":method});
    if let Some(name) = request.name() {
        headers["Mcp-Name"] = json!(name);
    }
    Ok(serde_json::from_value(json!({
        "name":label, "user":user.name, "headers":headers,
        "body":{"jsonrpc":"2.0","id":id,"method":method,"params":params}
    }))?)
}

async fn measure(base: &str, lists: Vec<Workload>) -> anyhow::Result<Value> {
    use crate::{report::Latency, stats::Summary};
    use std::{collections::BTreeMap, sync::Arc};
    use tokio::{sync::Barrier, task::JoinSet};
    let barrier = Arc::new(Barrier::new(lists.len()));
    let mut workers = JoinSet::new();
    for list in lists {
        let url = base.to_owned();
        let start = barrier.clone();
        workers.spawn(async move {
            start.wait().await;
            let recorded = crate::load::run(&url, &list, 1, None, 0, None).await?;
            ensure!(
                recorded.errors.iter().all(|&n| n == 0),
                "probe errors: {:?}",
                recorded.error_samples
            );
            anyhow::Ok((list.requests, recorded.samples))
        });
    }
    let mut all = Vec::new();
    let mut by_label = BTreeMap::<String, Vec<u64>>::new();
    while let Some(worker) = workers.join_next().await {
        let (requests, samples) = worker??;
        ensure!(requests.len() == samples.len(), "missing request results");
        for (request, values) in requests.into_iter().zip(samples) {
            let [sample] = values.as_slice() else {
                anyhow::bail!("expected one sample per sending")
            };
            all.push(*sample);
            by_label.entry(request.name).or_default().push(*sample);
        }
    }
    let summarize = |v| Summary::from_samples(v).map(Latency::from);
    let mut operations = json!({});
    for (label, samples) in by_label {
        operations[label] = json!({"requests":samples.len(),"latency_us":summarize(samples)});
    }
    Ok(json!({"requests":all.len(),"overall_us":summarize(all),"operations":operations}))
}

impl Probe {
    fn expected(self) -> Value {
        match self {
            Self::McpHit | Self::GraphqlHit => {
                json!({"hit":1600,"miss":16,"coalesced":0,"bypass":0})
            }
            Self::McpMiss | Self::GraphqlMiss => {
                json!({"hit":0,"miss":1616,"coalesced":0,"bypass":0})
            }
            _ => json!({}),
        }
    }

    pub(super) fn configure(self, metadata: &mut Value) -> anyhow::Result<()> {
        if matches!(
            self,
            Self::GraphqlHit | Self::GraphqlMiss | Self::McpHit | Self::McpMiss
        ) {
            let objects = metadata["subgraphs"]
                .as_array_mut()
                .context("missing subgraphs")?
                .iter_mut()
                .filter_map(|sg| sg["objects"].as_array_mut())
                .find(|objects| {
                    objects
                        .iter()
                        .any(|o| o["kind"] == "Model" && o["definition"]["name"] == "Invoice")
                })
                .context("missing Invoice model")?;
            objects.push(serde_json::from_str(include_str!(
                "../../tests/fixtures/invoice-policy.json"
            ))?);
        }
        Ok(())
    }

    fn counters(self, text: &str) -> anyhow::Result<Value> {
        ensure!(!text.contains("role="), "unexpected role label");
        let mut counts = json!({});
        for line in text
            .lines()
            .filter(|l| l.starts_with("mokeql_result_cache_total{"))
        {
            let (event, n) = line
                .strip_prefix(r#"mokeql_result_cache_total{model="default.Invoice",event=""#)
                .and_then(|s| s.split_once("\"} "))
                .context("unexpected result cache labels")?;
            ensure!(counts.get(event).is_none(), "duplicate event");
            counts[event] = json!(n.parse::<u64>()?);
        }
        ensure!(
            counts == self.expected(),
            "unexpected {self:?} cache counters: {counts}"
        );
        Ok(counts)
    }

    pub(super) async fn run(self, replay: &Replay, clients: usize) -> anyhow::Result<Value> {
        let client = super::Client::new(replay)?;
        let lists = self.lists(replay, clients)?;
        if matches!(self, Self::Replay) {
            client.warm(replay).await?;
        } else {
            measure(&client.base, vec![self.warm_list(replay)?]).await?;
        }
        let mut report = measure(&client.base, lists).await?;
        let metrics = client
            .http
            .get(format!("{}/metrics", client.base))
            .send()
            .await?
            .error_for_status()?
            .text()
            .await?;
        report["counters"] = self.counters(&metrics)?;
        report["role_labels"] = json!(false);
        report["verified_tokens"] = json!(crate::cache_stats::Reading::parse(&metrics));
        report["admitted_after_wait"] = json!(
            metrics
                .lines()
                .find_map(|l| l.strip_prefix("mokeql_admission_admitted_after_wait_total "))
                .map(str::parse::<u64>)
                .transpose()?
        );
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const FIXTURE: &str = include_str!("../../workloads/replay/mcp_agent_sessions.json");
    #[test]
    fn session_probe_keeps_whole_sessions_in_order_on_the_same_worker() {
        let fixture = Replay::parse(FIXTURE).unwrap();
        let lists = Probe::Replay.lists(&fixture, 8).unwrap();
        assert_eq!(lists.len(), 8);
        assert_eq!(lists.iter().map(|l| l.requests.len()).sum::<usize>(), 1656);
        let first = &lists[0].requests;
        let names: Vec<_> = first.iter().take(6).map(|r| r.name.as_str()).collect();
        assert_eq!(
            names,
            ["discover", "tools", "resources", "schema", "card", "lookup"]
        );
        let users: Vec<_> = first
            .iter()
            .filter(|r| r.name == "discover")
            .take(3)
            .map(|r| r.user.as_deref().unwrap().rsplit('-').next().unwrap())
            .collect();
        assert_eq!(users, ["0", "8", "16"]);
        assert!(
            first
                .iter()
                .take_while(|r| r.name != "count")
                .all(|r| r.user == first[0].user)
        );
    }

    #[test]
    fn session_probe_covers_every_cache_key_and_never_reuses_a_forced_miss() {
        let fixture = Replay::parse(FIXTURE).unwrap();
        let lists = Probe::GraphqlMiss.lists(&fixture, 8).unwrap();
        let second = &lists[1].requests;
        assert_eq!(second.len(), 200);
        assert_eq!(second[0].name, "first");
        assert_eq!(second[0].user.as_deref(), Some("admin-b"));
        assert!(second[0].query.as_ref().unwrap().contains("offset: 0"));
        assert_eq!(second[4].user.as_deref(), Some("user-a"));
        let warm = Probe::GraphqlMiss.warm_list(&fixture).unwrap();
        let keys: std::collections::BTreeSet<_> =
            warm.requests.iter().map(|r| (&r.user, &r.name)).collect();
        assert_eq!(keys.len(), 16);
        let samples: std::collections::BTreeSet<_> = std::iter::once(&warm)
            .chain(&lists)
            .flat_map(|l| &l.requests)
            .map(|r| &r.headers["x-mokeql-sample"])
            .collect();
        assert_eq!(samples.len(), 1616);
        let hits = Probe::McpHit.lists(&fixture, 1).unwrap();
        assert!(
            hits[0]
                .requests
                .iter()
                .all(|r| r.body.is_some() && r.headers["x-mokeql-sample"] == "00000000")
        );
    }

    #[tokio::test]
    async fn session_probe_pools_both_lists_and_rejects_incomplete_samples() {
        use crate::stub::{Mode, Stub};
        let replay = Replay::parse(FIXTURE).unwrap();
        let lists = || {
            (0..2)
                .map(|i| Probe::GraphqlPlain.invoice(&replay, i, 4, 4 * i).unwrap())
                .collect()
        };
        let stub = Stub::start(Mode::Ok).await;
        let report = measure(&stub.url, lists()).await.unwrap();
        assert_eq!(report["requests"], 8);
        assert_eq!(report["operations"]["count"]["requests"], 2);
        assert!(report["overall_us"]["p99"].is_number());
        let failing = Stub::start(Mode::ShedEvery(2)).await;
        assert!(measure(&failing.url, lists()).await.is_err());
    }

    #[test]
    fn session_probe_requires_a_cold_fill_for_each_key_and_no_role_labels() {
        let mut metadata = json!({"subgraphs":[{"name":"default","objects":[{"kind":"Model","definition":{"name":"Invoice"}}]}]});
        let original = metadata.clone();
        Probe::GraphqlPlain.configure(&mut metadata).unwrap();
        assert_eq!(metadata, original);
        Probe::McpHit.configure(&mut metadata).unwrap();
        assert_eq!(
            metadata["subgraphs"][0]["objects"][1]["definition"]["keyBy"]["headers"][0],
            "x-mokeql-sample"
        );
        let metrics = ["hit", "miss", "bypass", "coalesced"]
            .into_iter()
            .zip([1600, 16, 0, 0])
            .map(|(event, n)| {
                format!(
                    r#"mokeql_result_cache_total{{model="default.Invoice",event="{event}"}} {n}"#
                )
            })
            .collect::<Vec<_>>()
            .join("\n");
        assert!(Probe::McpHit.counters(&metrics).is_ok());
        assert!(Probe::McpMiss.counters(&metrics).is_err());
        assert!(
            Probe::McpHit
                .counters(&metrics.replace("event=", "role=\"admin\",event="))
                .is_err()
        );
        assert!(Probe::McpPlain.counters(&metrics).is_err());
    }
}
