//! The event-driven local command channel for the ShellCraft daemon.

#[cfg(unix)]
mod terminal;
mod transport;

use std::error::Error;
use std::io::{self, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use craft_i18n::{Embedded, I18n, Word, WordTemplate, Words};
use craft_ipc::{Discovery, InstanceRecord};
use serde_json::{Value, json};
use shellcraft_daemon_client::{COMMAND_UNAVAILABLE, DAEMON_ID, DaemonError, MAX_LINE, VERSION_METHOD, discovery_io, lock_discovery, runtime_dir};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::task::JoinSet;
use tokio::time::{Instant, timeout, timeout_at};

const MAX_CONNECTIONS: usize = 16;
const IO_TIMEOUT: Duration = Duration::from_secs(5);

const CATALOGS: &Embedded = &[];
type StartupError = Box<dyn Error + Send + Sync>;

fn main() -> ExitCode {
    let Err(error) = start() else { return ExitCode::SUCCESS };
    let _ = writeln!(io::stderr().lock(), "{}", startup_error(&words(), error.as_ref()));
    ExitCode::FAILURE
}

fn words() -> Words {
    let (catalog, _) = I18n::new(CATALOGS, &[]);
    let language = catalog.system_lang();
    Words::from_i18n(Arc::new(catalog), language)
}

fn start() -> Result<(), StartupError> {
    if let Some(argument) = std::env::args_os().nth(1) {
        #[cfg(unix)]
        if argument == terminal::HOST_ARGUMENT {
            return terminal::run_host(std::env::args_os().skip(2)).map_err(Into::into);
        }
        let _ = argument;
        return Err(DaemonError::Message("Usage: shellcraftd").into());
    }
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build()?;
    runtime.block_on(serve_daemon())
}

fn startup_error(words: &Words, error: &(dyn Error + 'static)) -> String {
    let detail = error_detail(words, error);
    WordTemplate::new(words.get(Word::plain("Could not run the ShellCraft daemon: {error}"))).fill(&[("error", &detail)])
}

fn error_detail(words: &Words, error: &(dyn Error + 'static)) -> String {
    #[cfg(unix)]
    if let Some(error) = error.downcast_ref::<terminal::HostStartupFailure>() {
        return WordTemplate::new(words.get(Word::plain("Could not start the terminal: {error}"))).fill(&[("error", &error.0)]);
    }
    match error.downcast_ref::<DaemonError>() {
        Some(DaemonError::Message(key)) => words.get(Word::plain(key)).into_owned(),
        _ => error.to_string(),
    }
}

async fn serve_daemon() -> Result<(), StartupError> {
    let runtime = discovery_io(runtime_dir).await??;
    let lock = lock_discovery(&runtime).await?;
    let reactor = tokio::runtime::Handle::current();
    let (runtime, listener, token, discovery) = discovery_io(move || {
        let _lock = lock;
        // The native listener registers with Tokio, even though binding and publication run on
        // the filesystem worker.
        let _reactor = reactor.enter();
        Discovery::scan(&runtime)?;
        let listener = transport::Listener::bind(&runtime)?;
        let record = InstanceRecord::new(DAEMON_ID, env!("CARGO_PKG_VERSION"), std::process::id(), listener.endpoint())?;
        let token: Arc<str> = Arc::from(record.token.as_str());
        let discovery = Discovery::publish(&runtime, record)?;
        Ok::<_, StartupError>((runtime, listener, token, discovery))
    })
    .await??;
    #[cfg(unix)]
    let hosts = terminal::Hosts::new(&runtime);
    let result = run(
        &listener,
        token,
        #[cfg(unix)]
        hosts,
    )
    .await;
    let lock = lock_discovery(&runtime).await;
    discovery_io(move || {
        let _lock = lock?;
        let removed = discovery.remove();
        drop(listener);
        removed?;
        Ok::<_, StartupError>(())
    })
    .await??;
    result?;
    Ok(())
}

async fn run(listener: &transport::Listener, token: Arc<str>, #[cfg(unix)] hosts: terminal::Hosts) -> io::Result<()> {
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
                #[cfg(unix)]
                let hosts = hosts.clone();
                clients.spawn(async move {
                    let _ = serve(&mut peer.0, &token, #[cfg(unix)] &hosts).await;
                });
            }
            _ = clients.join_next(), if !clients.is_empty() => {}
        }
    }
    clients.shutdown().await;
    Ok(())
}

async fn serve(stream: impl AsyncRead + AsyncWrite + Unpin, token: &str, #[cfg(unix)] hosts: &terminal::Hosts) -> io::Result<()> {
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
        #[cfg(unix)]
        let mut terminal_open = None;
        craft_control_protocol::serve_lines(line.as_slice(), &mut reply, token, MAX_LINE, |method, params| {
            dispatched = true;
            #[cfg(unix)]
            if method == terminal::OPEN_METHOD {
                terminal_open = Some(params);
                return None;
            }
            Some(command(&method, &params))
        });
        #[cfg(unix)]
        if let Some(params) = terminal_open {
            let result = hosts.open(params).await;
            let mut response = Some(match result {
                Ok(value) => json!({"ok": true, "result": value}),
                Err(error) => json!({"ok": false, "error": error_detail(&words(), error.as_ref())}),
            });
            reply.clear();
            // Reuse the control envelope after completing the authenticated request off-thread.
            craft_control_protocol::serve_lines(line.as_slice(), &mut reply, token, MAX_LINE, |_, _| response.take());
        }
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
        None => json!({"ok": false, "error": COMMAND_UNAVAILABLE}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn translates_daemon_startup_diagnostics_and_keeps_system_details() {
        let usage = "Usage: shellcraftd";
        let invalid_root = "SHELLCRAFT_RUNTIME_DIR must be an absolute path.";
        let text = format!(
            "\t{usage}\tAufruf: shellcraftd\n\t{invalid_root}\tSHELLCRAFT_RUNTIME_DIR braucht einen absoluten Pfad.\n\tCould not run the ShellCraft daemon: {{error}}\tShellCraft-Daemon konnte nicht starten: {{error}}"
        );
        let (catalog, problems) = I18n::from_owned([("de".into(), String::new(), text)], &["de"]);
        assert!(problems.is_empty(), "{problems:?}");
        let language = catalog.languages()[1];
        let words = Words::from_i18n(Arc::new(catalog), language);
        assert_eq!(startup_error(&words, &DaemonError::Message(usage)), "ShellCraft-Daemon konnte nicht starten: Aufruf: shellcraftd");
        assert_eq!(
            startup_error(&words, &DaemonError::Message(invalid_root)),
            "ShellCraft-Daemon konnte nicht starten: SHELLCRAFT_RUNTIME_DIR braucht einen absoluten Pfad."
        );
        assert_eq!(startup_error(&words, &io::Error::other(usage)), "ShellCraft-Daemon konnte nicht starten: Usage: shellcraftd");
    }
}
