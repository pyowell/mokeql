//! Single-node extension. The connected Unix stream is the opaque lease.
//! No user-selected table, SQL, identifier, path or connection string crosses it.
use anyhow::{ensure, Result};
use axum::{
    body::to_bytes,
    extract::Request,
    http::{header, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use ndc_postgres_configuration::{get_connect_options, ConnectionSettings};
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{
    postgres::{PgConnectOptions, PgConnection},
    Connection,
};
use std::{
    env, fs,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{UnixListener, UnixStream},
    sync::{OwnedSemaphorePermit, Semaphore},
    time::{timeout, timeout_at, Instant},
};

const CREATE: &str =
    "CREATE TEMP TABLE mokeql_rows (ordinal bigint PRIMARY KEY, payload bytea NOT NULL)";
const IO: Duration = Duration::from_secs(5);

// Preserve the SDK's bearer and version checks. A compressed response cannot be patched.
pub async fn advertise(mut request: Request, next: Next) -> Result<Response, StatusCode> {
    let capabilities = request.method() == "GET" && request.uri().path() == "/capabilities";
    if capabilities {
        request.headers_mut().remove(header::ACCEPT_ENCODING);
    }
    let response = next.run(request).await;
    if !capabilities || !response.status().is_success() {
        return Ok(response);
    }
    let bytes = to_bytes(response.into_body(), 1 << 20)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let mut body: Value =
        serde_json::from_slice(&bytes).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    body["capabilities"]["query"]["working_sets"] = json!({
        "create": {}, "ordered_page": {}, "renew": {}, "drop": {}
    });
    Ok(Json(body).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Limits {
    leases: u32,
    rows: u32,
    bytes: u32,
    total_rows: u32,
    total_bytes: u32,
    seconds: u32,
}

pub struct Server {
    _lock: fs::File,
    listener: UnixListener,
    options: PgConnectOptions,
    limits: Limits,
}

impl Server {
    pub async fn configured(settings: &ConnectionSettings) -> Result<Option<Self>> {
        let Some(raw) = env::var_os("MOKEQL_LEASE_LIMITS") else {
            return Ok(None);
        };
        let limits: Limits =
            serde_json::from_str(raw.to_str().ok_or_else(|| anyhow::anyhow!("limits"))?)?;
        ensure!(
            limits.leases > 0
                && limits.rows > 0
                && limits.bytes >= 3
                && limits.rows <= limits.total_rows
                && limits.bytes <= limits.total_bytes
                && (1..=86400).contains(&limits.seconds)
        );
        let ConnectionSettings::Static {
            connection_uri,
            ssl,
        } = settings
        else {
            anyhow::bail!("one static source required")
        };
        let options = get_connect_options(connection_uri.inner(), ssl.inner())?
            .application_name("mokeql_working_set");
        let dir = PathBuf::from(env::var("MOKEQL_LEASE_DIR")?);
        let meta = fs::symlink_metadata(&dir)?;
        ensure!(dir.is_absolute() && meta.is_dir() && meta.permissions().mode() & 0o777 == 0o700);
        // Exclusive ownership before sweeping a socket left behind by a killed process.
        let lock = fs::File::open(&dir)?;
        lock.try_lock()?;
        let path = dir.join("leases.sock");
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            ensure!(metadata.file_type().is_socket());
            fs::remove_file(&path)?;
        }
        timeout(IO, async {
            let probe = connect(&options, &limits).await?;
            probe.close().await?;
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        Ok(Some(Self {
            _lock: lock,
            listener: UnixListener::bind(path)?,
            options,
            limits,
        }))
    }

    pub async fn run(self) -> Result<()> {
        let slots = Arc::new(Semaphore::new(self.limits.leases as usize));
        let rows = Arc::new(Semaphore::new(self.limits.total_rows as usize));
        let bytes = Arc::new(Semaphore::new(self.limits.total_bytes as usize));
        let server = Arc::new(self);
        loop {
            let (mut stream, _) = server.listener.accept().await?;
            let Ok(slot) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let server = server.clone();
            let mut usage = Usage {
                rows: rows.clone().try_acquire_many_owned(0)?,
                bytes: bytes.clone().try_acquire_many_owned(0)?,
                row_pool: rows.clone(),
                byte_pool: bytes.clone(),
            };
            tokio::spawn(async move {
                // Every exit, including protocol error or timeout, discards the
                // dedicated session before releasing its charges and closing the stream.
                let _ = server.serve(&mut stream, &mut usage).await;
                drop(usage);
                drop(slot);
                drop(stream);
            });
        }
    }

    async fn serve(&self, stream: &mut UnixStream, usage: &mut Usage) -> Result<()> {
        let ttl = Duration::from_secs(u64::from(self.limits.seconds));
        let mut expires = Instant::now() + ttl;
        let mut db = timeout_at(expires.min(Instant::now() + IO), async {
            let prefix = usage.frame(stream, &self.limits).await?;
            ensure!(matches!(prefix.as_slice(), [b'[', .., b']']));
            let mut db = connect(&self.options, &self.limits).await?;
            // Walk one raw row at a time. Do not build a prefix-sized index
            // before enforcing the row limit.
            let mut rest = &prefix[1..prefix.len() - 1];
            while !rest.is_empty() {
                let mut rows = serde_json::Deserializer::from_slice(rest)
                    .into_iter::<&serde_json::value::RawValue>();
                let row = rows
                    .next()
                    .ok_or_else(|| anyhow::anyhow!("missing row"))??;
                ensure!(row.get().len() == rows.byte_offset());
                usage
                    .append(&mut db, &self.limits, row.get().as_bytes())
                    .await?;
                rest = &rest[rows.byte_offset()..];
                if !rest.is_empty() {
                    ensure!(rest.len() > 1 && rest[0] == b',');
                    rest = &rest[1..];
                }
            }
            stream.write_u32(self.limits.seconds).await?;
            Ok::<_, anyhow::Error>(db)
        })
        .await??;
        let mut sealed = false;
        // Silence alone is not a renewal. Sweep even without a client request,
        // and leave the absolute deadline armed throughout every operation.
        let sweep = (ttl / 4).min(Duration::from_secs(30));
        let mut tick = tokio::time::interval_at(Instant::now() + sweep, sweep);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            let op = tokio::select! {
                biased;
                () = tokio::time::sleep_until(expires) => return Ok(()),
                _ = tick.tick() => {
                    timeout_at(expires.min(Instant::now() + IO), db.ping()).await??;
                    continue;
                }
                op = stream.read_u8() => op?,
            };
            let renew = timeout_at(expires.min(Instant::now() + IO), async {
                match op {
                    b'A' if !sealed => {
                        let ordinal = stream.read_u32().await? as usize;
                        ensure!(ordinal == usage.rows.num_permits());
                        let row = usage.frame(stream, &self.limits).await?;
                        let raw: &serde_json::value::RawValue = serde_json::from_slice(&row)?;
                        ensure!(raw.get().len() == row.len());
                        usage.append(&mut db, &self.limits, &row).await?;
                        stream.write_u8(b'+').await?;
                    }
                    b'P' => {
                        sealed = true;
                        let start = stream.read_u32().await?;
                        let end = stream.read_u32().await?;
                        ensure!(start < end && end - start <= 1000 && end as usize <= usage.rows.num_permits());
                        let rows: Vec<Vec<u8>> = sqlx::query_scalar(
                            "SELECT payload FROM pg_temp.mokeql_rows WHERE ordinal >= $1 AND ordinal < $2 ORDER BY ordinal"
                        )
                        .bind(i64::from(start))
                        .bind(i64::from(end))
                        .fetch_all(&mut db)
                        .await?;
                        ensure!(rows.len() == (end - start) as usize);
                        let length = rows.iter().map(Vec::len).sum::<usize>() + rows.len() + 1;
                        ensure!(length <= usage.bytes.num_permits());
                        stream.write_u32(u32::try_from(length)?).await?;
                        stream.write_u8(b'[').await?;
                        for (index, row) in rows.iter().enumerate() {
                            if index != 0 {
                                stream.write_u8(b',').await?;
                            }
                            stream.write_all(row).await?;
                        }
                        stream.write_u8(b']').await?;
                    }
                    b'R' if sealed => {
                        db.ping().await?;
                        stream.write_u8(b'+').await?;
                        match stream.read_u8().await? {
                            b'C' => {
                                // The session can disappear after preparation.
                                // Never acknowledge a renewal on a lost backend.
                                db.ping().await?;
                                return Ok(true);
                            }
                            b'-' => (),
                            _ => anyhow::bail!("renewal lost"),
                        }
                    }
                    _ => anyhow::bail!("invalid lease operation"),
                }
                Ok::<_, anyhow::Error>(false)
            }).await??;
            ensure!(Instant::now() < expires);
            if renew {
                expires = Instant::now() + ttl;
                timeout_at(expires.min(Instant::now() + IO), stream.write_u8(b'+')).await??;
            }
        }
    }
}

// A session lost with the process is reaped by Postgres. For a half-open
// network connection, the database also enforces idle and statement limits.
// Probe the same settings before advertising, including TEMP privileges.
async fn connect(options: &PgConnectOptions, limits: &Limits) -> Result<PgConnection> {
    let mut db = PgConnection::connect_with(options).await?;
    sqlx::query("SELECT set_config('idle_session_timeout', $1, false), set_config('statement_timeout', '5s', false)")
        .bind(format!("{}s", limits.seconds))
        .execute(&mut db)
        .await?;
    sqlx::query(CREATE).execute(&mut db).await?;
    Ok(db)
}

struct Usage {
    rows: OwnedSemaphorePermit,
    bytes: OwnedSemaphorePermit,
    row_pool: Arc<Semaphore>,
    byte_pool: Arc<Semaphore>,
}

impl Usage {
    // The first frame includes its own brackets and separators. Every
    // subsequent frame pays for its comma unless the prefix was empty.
    async fn frame(&mut self, stream: &mut UnixStream, limits: &Limits) -> Result<Vec<u8>> {
        let len = stream.read_u32().await?;
        let charge = len
            .checked_add(u32::from(self.rows.num_permits() != 0))
            .ok_or_else(|| anyhow::anyhow!("frame too large"))?;
        ensure!(len > 0 && self.bytes.num_permits() + charge as usize <= limits.bytes as usize);
        self.bytes
            .merge(self.byte_pool.clone().try_acquire_many_owned(charge)?);
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(len as usize)?;
        bytes.resize(len as usize, 0);
        stream.read_exact(&mut bytes).await?;
        Ok(bytes)
    }

    async fn append(&mut self, db: &mut PgConnection, limits: &Limits, row: &[u8]) -> Result<()> {
        let index = self.rows.num_permits();
        ensure!(index < limits.rows as usize);
        self.rows.merge(self.row_pool.clone().try_acquire_owned()?);
        sqlx::query("INSERT INTO pg_temp.mokeql_rows (ordinal, payload) VALUES ($1, $2)")
            .bind(i64::try_from(index)?)
            .bind(row)
            .execute(db)
            .await?;
        Ok(())
    }
}
