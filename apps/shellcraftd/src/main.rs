//! The event-driven local command channel for the ShellCraft daemon.

mod transport;

use std::io;
use std::sync::Arc;
use std::time::Duration;

use craft_ipc::{Discovery, InstanceRecord};
use serde_json::{Value, json};
use shellcraft_daemon_client::{DAEMON_ID, MAX_LINE, VERSION_METHOD, lock_discovery};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};

const MAX_CONNECTIONS: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

#[tokio::main(flavor = "multi_thread", worker_threads = 2)]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if std::env::args_os().len() != 1 {
        return Err("Usage: shellcraftd".into());
    }
    let runtime = shellcraft_daemon_client::runtime_dir()?;
    let (listener, token, discovery) = {
        let _lock = lock_discovery(&runtime)?;
        Discovery::scan(&runtime)?;
        let listener = transport::Listener::bind(&runtime)?;
        let record = InstanceRecord::new(DAEMON_ID, env!("CARGO_PKG_VERSION"), std::process::id(), listener.endpoint())?;
        let token: Arc<str> = Arc::from(record.token.as_str());
        (listener, token, Discovery::publish(&runtime, record)?)
    };
    let result = run(&listener, token).await;
    let _lock = lock_discovery(&runtime)?;
    discovery.remove()?;
    result?;
    Ok(())
}

async fn run(listener: &transport::Listener, token: Arc<str>) -> io::Result<()> {
    let mut clients = JoinSet::new();
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            result = &mut shutdown => {
                result?;
                break;
            }
            accepted = listener.accept(), if clients.len() < MAX_CONNECTIONS => {
                let mut peer = accepted?;
                let token = Arc::clone(&token);
                clients.spawn(async move {
                    let _ = serve(&mut peer.0, &token).await;
                });
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
        }
    }
    clients.shutdown().await;
    Ok(())
}

async fn serve(stream: impl AsyncRead + AsyncWrite + Unpin, token: &str) -> io::Result<()> {
    let (input, mut output) = tokio::io::split(stream);
    let mut input = BufReader::new(input);
    let mut line = Vec::new();
    let mut reply = Vec::new();
    let mut deadline = Instant::now() + IO_TIMEOUT;
    loop {
        line.clear();
        let count = timeout_at(deadline, (&mut input).take((MAX_LINE + 2) as u64).read_until(b'\n', &mut line)).await??;
        if count == 0 || !line.ends_with(b"\n") {
            return Ok(());
        }
        reply.clear();
        let mut dispatched = false;
        craft_control_protocol::serve_lines(line.as_slice(), &mut reply, token, MAX_LINE, |method, params| {
            dispatched = true;
            Some(command(&method, &params))
        });
        if reply.is_empty() {
            continue;
        }
        timeout(IO_TIMEOUT, output.write_all(&reply)).await??;
        if !dispatched {
            return Ok(());
        }
        deadline = Instant::now() + IO_TIMEOUT;
    }
}

fn command(method: &str, params: &Value) -> Value {
    match shellcraft_engine::command(method).filter(|spec| spec.id == VERSION_METHOD) {
        Some(spec) => match spec.execute(params) {
            Ok(value) => json!({"ok": true, "result": value}),
            Err(error) => json!({"ok": false, "error": error.message()}),
        },
        None => json!({"ok": false, "error": "The daemon does not offer this command."}),
    }
}
