use std::{
    io,
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use sqlx::{
    PgPool,
    postgres::{PgConnectOptions, PgPoolOptions, PgSslMode},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{
        TcpListener, TcpStream,
        tcp::{OwnedReadHalf, OwnedWriteHalf},
    },
    task::JoinHandle,
};

#[derive(Clone)]
enum Reply {
    Put,
    Commit,
    Count(Arc<AtomicUsize>),
}

type Captured = Arc<Mutex<Option<String>>>;

pub(super) struct LostAck {
    pub address: SocketAddr,
    captured: Captured,
    task: JoinHandle<()>,
}

impl LostAck {
    pub async fn s3(target: SocketAddr) -> anyhow::Result<Self> {
        Self::start(target, Reply::Put).await
    }

    pub async fn postgres(pool: &PgPool) -> anyhow::Result<(Self, PgPool)> {
        Self::postgres_with(pool, Reply::Commit, PgPoolOptions::new().max_connections(2)).await
    }

    pub async fn count_postgres(pool: &PgPool) -> anyhow::Result<(Self, PgPool, Arc<AtomicUsize>)> {
        let cycles = Arc::new(AtomicUsize::new(0));
        let options = PgPoolOptions::new()
            .max_connections(1)
            .test_before_acquire(false);
        let (tap, pool) = Self::postgres_with(pool, Reply::Count(cycles.clone()), options).await?;
        Ok((tap, pool, cycles))
    }

    async fn postgres_with(
        pool: &PgPool,
        reply: Reply,
        pool_options: PgPoolOptions,
    ) -> anyhow::Result<(Self, PgPool)> {
        let options = pool.connect_options();
        let target = tokio::net::lookup_host((options.get_host(), options.get_port()))
            .await?
            .find(|addr| addr.is_ipv4() && addr.ip().is_loopback())
            .ok_or_else(|| anyhow::anyhow!("PostgreSQL fault fixture requires IPv4 loopback"))?;
        let tap = Self::start(target, reply).await?;
        let options = PgConnectOptions::clone(&options)
            .host("127.0.0.1")
            .port(tap.address.port())
            .ssl_mode(PgSslMode::Disable);
        let pool = pool_options.connect_with(options).await?;
        Ok((tap, pool))
    }

    async fn start(target: SocketAddr, reply: Reply) -> anyhow::Result<Self> {
        anyhow::ensure!(
            target.ip().is_loopback(),
            "fault fixtures are loopback only"
        );
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = listener.local_addr()?;
        let captured = Captured::default();
        let capture = captured.clone();
        let task = tokio::spawn(async move {
            let mut sessions = tokio::task::JoinSet::new();
            loop {
                tokio::select! {
                    result = listener.accept() => {
                        let Ok((client, _)) = result else { return };
                        sessions.spawn(bridge(client, target, reply.clone(), capture.clone()));
                    }
                    _ = sessions.join_next(), if !sessions.is_empty() => {}
                }
            }
        });
        Ok(Self {
            address,
            captured,
            task,
        })
    }

    pub fn captured(&self) -> Option<String> {
        self.captured.lock().unwrap().clone()
    }
}

impl Drop for LostAck {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn bridge(
    client: TcpStream,
    target: SocketAddr,
    reply: Reply,
    capture: Captured,
) -> io::Result<()> {
    let upstream = TcpStream::connect(target).await?;
    client.set_nodelay(true)?;
    upstream.set_nodelay(true)?;
    let (mut client_read, mut client_write) = client.into_split();
    let (upstream_read, mut upstream_write) = upstream.into_split();
    let mut upstream_read = BufReader::new(upstream_read);
    // Returning drops both sockets without forwarding the successful reply.
    tokio::select! {
        r = tokio::io::copy(&mut client_read, &mut upstream_write) => r.map(|_| ()),
        r = async {
            match reply {
                Reply::Put => http_replies(&mut upstream_read, &mut client_write, &capture).await,
                reply => pg_replies(&mut upstream_read, &mut client_write, &capture, reply).await,
            }
        } => r,
    }
}

fn drop_once(captured: &Captured, value: &str) -> bool {
    let mut seen = captured.lock().unwrap();
    if seen.is_some() {
        return false;
    }
    *seen = Some(value.to_owned());
    true
}

async fn pg_replies(
    reader: &mut BufReader<OwnedReadHalf>,
    writer: &mut OwnedWriteHalf,
    capture: &Captured,
    reply: Reply,
) -> io::Result<()> {
    let mut packet = vec![0; 5];
    let mut executed = false;
    loop {
        let tag = reader.read_u8().await?;
        let length = reader.read_u32().await?;
        let n = length
            .checked_sub(4)
            .filter(|n| *n <= 16 * 1024 * 1024)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::InvalidData, "invalid fixture packet length")
            })?;
        packet.resize(5 + n as usize, 0);
        packet[0] = tag;
        packet[1..5].copy_from_slice(&length.to_be_bytes());
        reader.read_exact(&mut packet[5..]).await?;
        match &reply {
            Reply::Commit if tag == b'C' && &packet[5..] == b"COMMIT\0" => {
                if drop_once(capture, "COMMIT") {
                    return Ok(());
                }
            }
            Reply::Count(_) if tag == b'C' => executed = true,
            // Count command-bearing exchanges, not SQLx's bare Sync pool pings.
            Reply::Count(cycles) if tag == b'Z' && executed => {
                cycles.fetch_add(1, Ordering::Relaxed);
                executed = false;
            }
            _ => {}
        }
        writer.write_all(&packet).await?;
    }
}

async fn http_replies(
    reader: &mut BufReader<OwnedReadHalf>,
    writer: &mut OwnedWriteHalf,
    capture: &Captured,
) -> io::Result<()> {
    let mut header = Vec::new();
    loop {
        if reader.read_until(b'\n', &mut header).await? == 0 {
            return Ok(());
        }
        if !header.ends_with(b"\r\n\r\n") {
            continue;
        }
        let text = std::str::from_utf8(&header).map_err(io::Error::other)?;
        let mut lines = text.lines();
        let code = lines.next().and_then(|line| line.split_whitespace().nth(1));
        if code == Some("200")
            && lines
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("x-amz-version-id"))
                .is_some_and(|(_, version)| drop_once(capture, version.trim()))
        {
            return Ok(());
        }
        writer.write_all(&header).await?;
        if !code.is_some_and(|code| code.starts_with('1')) {
            return tokio::io::copy(reader, writer).await.map(|_| ());
        }
        header.clear();
    }
}
