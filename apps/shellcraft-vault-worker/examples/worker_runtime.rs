//! Runs the Worker, built with its `runtime-testing` feature, in the local Workers runtime
//! (`workerd`) and drives its routes over HTTP: creating a vault, appending and reading entries,
//! publishing and reading heads, storing and reading key wraps, a forged request, the object
//! routes, a replayed request, a transaction that fails, bodies over the bound, and requests past
//! the object's bound on waiting requests. After the runtime stops, it reads every Durable
//! Object's SQLite file and checks that only the created vault's object holds tables.
//!
//! `cargo xtask worker-runtime` builds the Worker, writes the runtime's configuration and runs this
//! with `<workerd> <configuration> <storage directory>`. With `--release-smoke`, it only checks
//! ordinary routes and empty vault storage on a production build. It exits with failure if a check fails.

use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, ExitStatus, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use craft_vault_relay::auth::MAX_BODY_LEN;
use craft_vault_relay::{DeviceId, Endpoint, Environment, ItemId, LogHead, ObjectHash, Request, Route, VaultId, body_hash, frame, sign};
use ed25519_dalek::{Signer, SigningKey};
use rusqlite::{Connection, OpenFlags};
use shellcraft_vault_worker::entry::{BODY_HASH_CONTEXT, ENTRY_HASH_CONTEXT, FORMAT_VERSION, KIND_ITEM, SIGNATURE_CONTEXT};
use shellcraft_vault_worker::gate::{MAX_WAITING, RETRY_AFTER_SECS};

/// The host requests are signed for: `VAULT_HOST` in `wrangler.toml`.
const HOST: &str = "localhost:8787";
const START_TIMEOUT: Duration = Duration::from_secs(12);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// The vault the checks create.
const CREATED: VaultId = VaultId::from_bytes([0x5e; 16]);

/// A vault that is never created. Requests to it read its object's schema and are refused.
const NEVER_CREATED: VaultId = VaultId::from_bytes([0x0a; 16]);

/// The vault whose object runs the transaction that fails.
const ROLLBACK: VaultId = VaultId::from_bytes([0x0b; 16]);

/// The tables of a created vault's database.
const VAULT_TABLES: &[&str] = &["devices", "entries", "heads", "schema_version", "vault", "wraps"];

/// The most requests the check of the object's bound holds open before it gives up.
const MAX_HELD: usize = 4 * MAX_WAITING;

type Check = Result<(), String>;

fn main() -> ExitCode {
    let mut args: Vec<PathBuf> = std::env::args_os().skip(1).map(PathBuf::from).collect();
    let release_smoke = args.last().is_some_and(|arg| arg.as_os_str() == "--release-smoke");
    if release_smoke {
        args.pop();
    }
    let [workerd, config, storage] = args.as_slice() else {
        eprintln!("usage: worker_runtime <workerd> <configuration> <storage directory> [--release-smoke]");
        return ExitCode::FAILURE;
    };
    match run(workerd, config, storage, release_smoke) {
        Ok(0) => ExitCode::SUCCESS,
        Ok(failed) => {
            eprintln!("{failed} checks failed");
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Starts the runtime, runs the checks, stops the runtime and checks its storage. Returns the
/// number of checks that failed.
fn run(workerd: &Path, config: &Path, storage: &Path, release_smoke: bool) -> Result<usize, String> {
    let mut runtime = Runtime::start(workerd, config, release_smoke)?;
    if release_smoke {
        let mut failed = release_routes(runtime.addr);
        runtime.stop()?;
        failed += report("the unknown vault leaves no application tables", empty_vault_storage(storage));
        return Ok(failed);
    }

    let server = Server { addr: runtime.addr, first: Device::new(1), outsider: Device::new(9) };
    let mut failed = 0;
    let checks: &[(&str, fn(&Server) -> Check)] = &[
        ("a vault is created with its first entry", created),
        ("a device appends entries and reads them back", appended_and_read),
        ("a device publishes its head and reads the vault's heads", heads),
        ("key wraps are stored and read back", wraps),
        ("a forged request is answered like one from a device that is not enrolled", forged),
        ("the object routes are answered with 501", objects),
        ("a replayed request is refused", replayed),
        ("requests to a vault that was never created are refused", never_created),
        ("a transaction that fails keeps none of its changes", rollback),
        ("bodies over 1 MiB are refused with 413", too_large),
        ("requests past the object's bound are answered with 429", flooded),
    ];
    for (name, check) in checks {
        failed += report(name, check(&server));
    }
    runtime.stop()?;
    failed += report("only the created vault's object holds tables", stored_tables(storage));
    Ok(failed)
}

fn release_routes(addr: SocketAddr) -> usize {
    let append = Route::new(NEVER_CREATED, Endpoint::Append).path();
    let read = Route::new(NEVER_CREATED, Endpoint::Read { after: 1 }).path();
    [
        ("unrelated route", "GET", "/v1/other", 404),
        ("wrong method", "DELETE", append.as_str(), 405),
        ("unsigned read of an unknown vault", "GET", read.as_str(), 401),
    ]
    .into_iter()
    .map(|(name, method, path, expected)| report(name, send(addr, method, path, &[], b"").and_then(|response| response.expect(expected, name))))
    .sum()
}

/// Prints the result of the check `name` and returns 1 when it failed.
fn report(name: &str, result: Check) -> usize {
    match result {
        Ok(()) => {
            println!("ok      {name}");
            0
        }
        Err(error) => {
            println!("FAILED  {name}: {error}");
            1
        }
    }
}

/// The running `workerd` process and the address it serves on.
struct Runtime {
    child: Child,
    addr: SocketAddr,
}

impl Runtime {
    /// Starts `workerd serve` with `config` and waits for the line that names its HTTP port, which
    /// it writes to its standard output once it listens.
    fn start(workerd: &Path, config: &Path, release_smoke: bool) -> Result<Self, String> {
        let mut command = Command::new(workerd);
        command.arg("serve").arg(config).arg("--control-fd=1").stdin(Stdio::null()).stdout(Stdio::piped());
        if release_smoke {
            command.env_clear();
            for key in ["SystemRoot", "TEMP", "TMP"] {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
        }
        let child = command.spawn().map_err(|e| format!("{}: {e}", workerd.display()))?;
        let mut runtime = Runtime { child, addr: SocketAddr::from(([127, 0, 0, 1], 0)) };
        runtime.wait_for_start(START_TIMEOUT)?;
        Ok(runtime)
    }

    /// Observes the listening port or reaps a runtime that failed to start.
    fn wait_for_start(&mut self, timeout: Duration) -> Check {
        match self.listening_port(timeout) {
            Ok(port) => {
                self.addr.set_port(port);
                Ok(())
            }
            Err(error) => {
                let Err(cleanup) = self.stop() else {
                    return Err(error);
                };
                Err(format!("{error}; cleanup: {cleanup}"))
            }
        }
    }

    fn listening_port(&mut self, timeout: Duration) -> Result<u16, String> {
        let stdout = self.child.stdout.take().ok_or("workerd has no standard output")?;
        let (ready, receive) = mpsc::sync_channel(1);
        thread::Builder::new()
            .name("workerd-startup".into())
            .spawn(move || {
                let mut line = String::new();
                let result = BufReader::new(stdout).take(4096).read_line(&mut line).map(|_| line);
                let _ = ready.send(result);
            })
            .map_err(|e| format!("reading workerd's startup output: {e}"))?;
        let line = receive
            .recv_timeout(timeout)
            .map_err(|e| format!("waiting for workerd to listen: {e}"))?
            .map_err(|e| format!("reading workerd's output: {e}"))?;
        line.split_once("\"port\":")
            .and_then(|(_, rest)| rest.trim_end_matches(|c: char| !c.is_ascii_digit()).parse::<u16>().ok())
            .ok_or_else(|| format!("workerd stopped before it listened: {line:?}"))
    }

    /// Stops the runtime and reaps it so its storage files are closed.
    fn stop(&mut self) -> Check {
        let wait = |child: &mut Child| child.try_wait().map_err(|e| format!("waiting for workerd: {e}"));
        if let Some(status) = wait(&mut self.child)? {
            return Err(format!("workerd exited unexpectedly with {status}"));
        }
        self.child.kill().map_err(|e| format!("stopping workerd: {e}"))?;
        let deadline = Instant::now() + STOP_TIMEOUT;
        loop {
            if let Some(status) = wait(&mut self.child)? {
                // Another exit with this same status can race the last live check and kill.
                return if expected_kill_status(status) { Ok(()) } else { Err(format!("workerd exited unexpectedly with {status}")) };
            }
            if Instant::now() >= deadline {
                return Err("workerd did not exit within the stop timeout".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

#[cfg(unix)]
fn expected_kill_status(status: ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    status.signal() == Some(9) // Child::kill sends SIGKILL.
}

#[cfg(windows)]
fn expected_kill_status(status: ExitStatus) -> bool {
    status.code() == Some(1) // Child::kill passes 1 to TerminateProcess.
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// The Worker in the runtime, and the devices that sign requests to it.
struct Server {
    addr: SocketAddr,
    first: Device,
    outsider: Device,
}

impl Server {
    /// Sends `method` `path` with `headers` and `body`, and reads the response.
    fn send(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<Response, String> {
        send(self.addr, method, path, headers, body)
    }

    /// Sends a request for `route` with `body`, signed by `device` with its next counter.
    fn signed(&self, device: &Device, route: &Route, body: &[u8]) -> Result<Response, String> {
        let authorization = device.sign(route, body)?;
        self.send(route.endpoint.method().as_str(), &route.path(), &[("authorization", &authorization)], body)
    }

    /// The first entry of [`CREATED`], which enrolls the first device, and the log's head after it.
    fn genesis(&self) -> (Vec<u8>, LogHead) {
        let genesis = self.first.enroll(CREATED, EMPTY);
        let head = after(EMPTY, &genesis);
        (genesis, head)
    }
}

fn send(addr: SocketAddr, method: &str, path: &str, headers: &[(&str, &str)], body: &[u8]) -> Result<Response, String> {
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let connect = deadline_left(deadline).map_err(|e| format!("connecting: {e}"))?;
    let socket = TcpStream::connect_timeout(&addr, connect).map_err(|e| format!("connecting: {e}"))?;
    let mut stream = RequestStream { socket, deadline };
    let mut head = format!("{method} {path} HTTP/1.1\r\nhost: {HOST}\r\nconnection: close\r\ncontent-length: {}\r\n", body.len());
    for (name, value) in headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body)).map_err(|e| format!("sending: {e}"))?;
    stream.socket.shutdown(std::net::Shutdown::Write).map_err(|e| format!("sending: {e}"))?;
    Response::read(&mut stream)
}

fn deadline_left(deadline: Instant) -> io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() { Err(io::ErrorKind::TimedOut.into()) } else { Ok(remaining) }
}

/// Uses one deadline for repeated socket reads and partial writes.
struct RequestStream {
    socket: TcpStream,
    deadline: Instant,
}

impl Read for RequestStream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.socket.set_read_timeout(Some(deadline_left(self.deadline)?))?;
        self.socket.read(bytes)
    }
}

impl Write for RequestStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.socket.set_write_timeout(Some(deadline_left(self.deadline)?))?;
        self.socket.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.flush()
    }
}

/// A response's status, headers and body.
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Response {
    /// Reads a response from `stream` until the server closes it.
    fn read(stream: &mut impl Read) -> Result<Self, String> {
        let mut raw = Vec::new();
        stream.read_to_end(&mut raw).map_err(|e| format!("reading the response: {e}"))?;
        let end = raw.windows(4).position(|w| w == b"\r\n\r\n").ok_or("the response has no end of headers")?;
        let head = String::from_utf8_lossy(&raw[..end]);
        let mut lines = head.split("\r\n");
        let status = lines
            .next()
            .and_then(|line| line.split(' ').nth(1))
            .and_then(|code| code.parse().ok())
            .ok_or_else(|| format!("the status line is malformed: {head:?}"))?;
        let headers: Vec<(String, String)> =
            lines.filter_map(|line| line.split_once(':')).map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_owned())).collect();
        let rest = &raw[end + 4..];
        let chunked = headers.iter().any(|(name, value)| name == "transfer-encoding" && value.eq_ignore_ascii_case("chunked"));
        let body = if chunked { dechunk(rest)? } else { rest.to_vec() };
        Ok(Self { status, headers, body })
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, value)| value.as_str())
    }

    /// The status and body, for a check's error message.
    fn describe(&self) -> String {
        format!("{} {:?}", self.status, String::from_utf8_lossy(&self.body))
    }

    /// `Ok` when the status is `status`, otherwise an error naming `what`.
    fn expect(&self, status: u16, what: &str) -> Check {
        if self.status == status { Ok(()) } else { Err(format!("{what}: expected {status}, got {}", self.describe())) }
    }
}

/// The body of a chunked response.
fn dechunk(mut rest: &[u8]) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let line_end = rest.windows(2).position(|w| w == b"\r\n").ok_or("a chunk has no size line")?;
        let size_text = String::from_utf8_lossy(&rest[..line_end]);
        let size =
            usize::from_str_radix(size_text.split(';').next().unwrap_or("").trim(), 16).map_err(|_| format!("bad chunk size {size_text:?}"))?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            return Ok(body);
        }
        let chunk = rest.get(..size).ok_or("a chunk is shorter than its size")?;
        body.extend_from_slice(chunk);
        rest = rest.get(size + 2..).ok_or("a chunk has no end")?;
    }
}

/// The head before a vault's first entry.
const EMPTY: LogHead = LogHead { len: 0, hash: [0; 32] };

/// A device with its key and the counter of its last request.
struct Device {
    id: DeviceId,
    key: SigningKey,
    counter: std::cell::Cell<u64>,
}

impl Device {
    fn new(seed: u8) -> Self {
        Self { id: DeviceId::from_bytes([seed; 16]), key: SigningKey::from_bytes(&[seed; 32]), counter: std::cell::Cell::new(0) }
    }

    /// A device-add entry that enrolls this device, signed by it, after `head`.
    fn enroll(&self, vault: VaultId, head: LogHead) -> Vec<u8> {
        let id = craft_vault::DeviceId(*self.id.as_bytes());
        let wrap = craft_vault::WrapSecretKey::from_seed(&self.key.to_bytes());
        let draft = craft_vault::EntryDraft::device_add(id, &self.key.verifying_key(), wrap.public_key(), 0);
        craft_vault::Entry::sign(craft_vault::VaultId(*vault.as_bytes()), head.len, craft_vault::EntryHash(head.hash), id, &self.key, &draft)
            .to_bytes()
    }

    /// An item entry with `body`, signed by this device, after `head`.
    fn item(&self, vault: VaultId, head: LogHead, body: &[u8]) -> Vec<u8> {
        entry(vault, head, self.id, &self.key, KIND_ITEM, body)
    }

    /// The authorization header of this device's next request.
    fn sign(&self, route: &Route, body: &[u8]) -> Result<String, String> {
        self.counter.set(self.counter.get() + 1);
        self.sign_as(self.id, route, body, self.counter.get())
    }

    /// The authorization header of a request that names `device` and carries `counter`, signed
    /// with this device's key.
    fn sign_as(&self, device: DeviceId, route: &Route, body: &[u8], counter: u64) -> Result<String, String> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|e| e.to_string())?.as_secs();
        let request = Request { environment: Environment::Staging, host: HOST, route, body_hash: body_hash(body) };
        sign(&self.key, device, &request, now, counter).map(|auth| auth.header_value()).map_err(|e| e.to_string())
    }
}

/// A vault entry, format version 1, signed with `key`.
fn entry(vault: VaultId, head: LogHead, device: DeviceId, key: &SigningKey, kind: u16, body: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&FORMAT_VERSION.to_be_bytes());
    out.extend_from_slice(&kind.to_be_bytes());
    out.extend_from_slice(vault.as_bytes());
    out.extend_from_slice(&head.len.to_be_bytes());
    out.extend_from_slice(&head.hash);
    out.extend_from_slice(device.as_bytes());
    out.extend_from_slice(&1_000u64.to_be_bytes());
    out.extend_from_slice(&[0x42; 16]);
    out.extend_from_slice(&3u64.to_be_bytes());
    out.extend_from_slice(&[0x24; 32]);
    out.extend_from_slice(&blake3::derive_key(BODY_HASH_CONTEXT, body));
    out.extend_from_slice(&u32::try_from(body.len()).unwrap_or(u32::MAX).to_be_bytes());
    let signature = key.sign(&[SIGNATURE_CONTEXT, &out].concat()).to_bytes();
    out.extend_from_slice(&signature);
    out.extend_from_slice(body);
    out
}

/// The head after `entry`, which follows `head`.
fn after(head: LogHead, entry: &[u8]) -> LogHead {
    let mut hasher = blake3::Hasher::new_derive_key(ENTRY_HASH_CONTEXT);
    hasher.update(entry.get(..240).unwrap_or(entry));
    LogHead { len: head.len + 1, hash: *hasher.finalize().as_bytes() }
}

/// A head as the relay sends it: the length as a big-endian `u64`, then the hash.
fn head_bytes(head: LogHead) -> Vec<u8> {
    [&head.len.to_be_bytes()[..], &head.hash].concat()
}

/// The path of a test route.
fn testing_path(vault: VaultId, action: &str) -> String {
    format!("/testing/{vault}/{action}")
}

fn created(server: &Server) -> Check {
    let (genesis, head) = server.genesis();
    let response = server.send("POST", &testing_path(CREATED, "create"), &[], &genesis)?;
    response.expect(201, "creating the vault")?;
    if response.body != head_bytes(head) {
        return Err(format!("the vault was created with head {:?}, not the head after its first entry", response.body));
    }
    server.send("POST", &testing_path(CREATED, "create"), &[], &genesis)?.expect(409, "creating the vault again")
}

fn appended_and_read(server: &Server) -> Check {
    let (genesis, head) = server.genesis();
    let item = server.first.item(CREATED, head, b"sealed item");
    let body = frame::join([&item[..]]);
    let response = server.signed(&server.first, &Route::new(CREATED, Endpoint::Append), &body)?;
    response.expect(200, "appending an entry")?;
    if response.body != head_bytes(after(head, &item)) {
        return Err("the append answered another head than the one after its entry".into());
    }
    let read = server.signed(&server.first, &Route::new(CREATED, Endpoint::Read { after: 0 }), b"")?;
    read.expect(200, "reading the log")?;
    if read.body != frame::join([&genesis[..], &item[..]]) {
        return Err(format!("the read returned {} bytes, not the two entries", read.body.len()));
    }
    let past = server.signed(&server.first, &Route::new(CREATED, Endpoint::Read { after: 2 }), b"")?;
    past.expect(200, "reading past the head")?;
    if !past.body.is_empty() {
        return Err("a read past the head returned entries".into());
    }
    let stale = server.signed(&server.first, &Route::new(CREATED, Endpoint::Append), &body)?;
    stale.expect(409, "appending after a head that moved")
}

fn heads(server: &Server) -> Check {
    let signed_head = b"the first device's signed head";
    let response = server.signed(&server.first, &Route::new(CREATED, Endpoint::PublishHead), signed_head)?;
    stored(&response, "publishing a head")?;
    let read = server.signed(&server.first, &Route::new(CREATED, Endpoint::Heads), b"")?;
    read.expect(200, "reading the heads")?;
    let expected = frame::join([&[&server.first.id.as_bytes()[..], signed_head].concat()[..]]);
    if read.body != expected { Err(format!("the heads read back are {:?}", read.body)) } else { Ok(()) }
}

fn wraps(server: &Server) -> Check {
    let item = ItemId::from_bytes([0x42; 16]);
    let wraps = b"the item's key wraps";
    let response = server.signed(&server.first, &Route::new(CREATED, Endpoint::PutWrap(item)), wraps)?;
    stored(&response, "storing key wraps")?;
    let read = server.signed(&server.first, &Route::new(CREATED, Endpoint::GetWrap(item)), b"")?;
    read.expect(200, "reading the key wraps")?;
    if read.body != wraps {
        return Err(format!("the key wraps read back are {:?}", read.body));
    }
    let other = ItemId::from_bytes([0x43; 16]);
    server.signed(&server.first, &Route::new(CREATED, Endpoint::GetWrap(other)), b"")?.expect(404, "reading the key wraps of an item without any")
}

/// `Ok` when `response` is a 204 with no body.
fn stored(response: &Response, what: &str) -> Check {
    response.expect(204, what)?;
    let length = response.header("content-length");
    if !response.body.is_empty() || length.is_some_and(|l| l != "0") || response.header("transfer-encoding").is_some() {
        return Err(format!("{what}: the 204 response has a body (content-length {length:?}, {} bytes)", response.body.len()));
    }
    Ok(())
}

fn forged(server: &Server) -> Check {
    let route = Route::new(CREATED, Endpoint::Devices);
    // The outsider's key, with the enrolled device's id and a counter it has not used.
    let forged = server.outsider.sign_as(server.first.id, &route, b"", 1_000)?;
    let forged = server.send("GET", &route.path(), &[("authorization", &forged)], b"")?;
    let outsider = server.signed(&server.outsider, &route, b"")?;
    outsider.expect(401, "a request from a device that is not enrolled")?;
    if (forged.status, &forged.body) != (outsider.status, &outsider.body) {
        return Err(format!("the forged request got {}, the one from a device that is not enrolled got {}", forged.describe(), outsider.describe()));
    }
    let devices = server.signed(&server.first, &route, b"")?;
    devices.expect(200, "reading the devices after the forged request")
}

fn objects(server: &Server) -> Check {
    let hash = ObjectHash::from_bytes([0x77; 32]);
    let put = server.signed(&server.first, &Route::new(CREATED, Endpoint::PutObject(hash)), b"sealed object")?;
    put.expect(501, "uploading an object")?;
    server.signed(&server.first, &Route::new(CREATED, Endpoint::GetObject(hash)), b"")?.expect(501, "downloading an object")
}

fn replayed(server: &Server) -> Check {
    let route = Route::new(CREATED, Endpoint::Devices);
    let authorization = server.first.sign(&route, b"")?;
    server.send("GET", &route.path(), &[("authorization", &authorization)], b"")?.expect(200, "the first request")?;
    server.send("GET", &route.path(), &[("authorization", &authorization)], b"")?.expect(401, "the same request again")
}

fn never_created(server: &Server) -> Check {
    let route = Route::new(NEVER_CREATED, Endpoint::Devices);
    server.send("GET", &route.path(), &[], b"")?.expect(401, "an unsigned request")?;
    server.signed(&server.first, &route, b"")?.expect(401, "a signed request")?;
    let hash = ObjectHash::from_bytes([0x77; 32]);
    server.signed(&server.first, &Route::new(NEVER_CREATED, Endpoint::PutObject(hash)), b"sealed object")?.expect(401, "an object upload")
}

fn rollback(server: &Server) -> Check {
    server.send("POST", &testing_path(ROLLBACK, "rollback"), &[], b"")?.expect(200, "the transaction that fails")
}

fn too_large(server: &Server) -> Check {
    let path = Route::new(CREATED, Endpoint::Append).path();
    // The front Worker refuses a declared length over the bound without reading the body.
    let mut stream = TcpStream::connect(server.addr).map_err(|e| e.to_string())?;
    let head = format!("POST {path} HTTP/1.1\r\nhost: {HOST}\r\nconnection: close\r\ncontent-length: {}\r\n\r\n", MAX_BODY_LEN + 1);
    stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    stream.shutdown(std::net::Shutdown::Write).map_err(|e| e.to_string())?;
    Response::read(&mut stream)?.expect(413, "a declared length over 1 MiB")?;
    // The object stops reading a body without a declared length at the bound.
    let mut stream = TcpStream::connect(server.addr).map_err(|e| e.to_string())?;
    let head = format!("POST {path} HTTP/1.1\r\nhost: {HOST}\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n");
    stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
    let chunk = vec![0x55u8; 64 * 1024];
    let mut sent = 0;
    while sent <= MAX_BODY_LEN {
        // The object may answer and close before the whole body is sent.
        if stream
            .write_all(format!("{:x}\r\n", chunk.len()).as_bytes())
            .and_then(|()| stream.write_all(&chunk))
            .and_then(|()| stream.write_all(b"\r\n"))
            .is_err()
        {
            break;
        }
        sent += chunk.len();
    }
    let _ = stream.write_all(b"0\r\n\r\n");
    let _ = stream.shutdown(std::net::Shutdown::Write);
    Response::read(&mut stream)?.expect(413, "a chunked body over 1 MiB")
}

fn flooded(server: &Server) -> Check {
    let path = Route::new(NEVER_CREATED, Endpoint::Append).path();
    let probe = Route::new(NEVER_CREATED, Endpoint::Devices).path();
    let mut held = Vec::new();
    let mut refused = None;
    // Each held request sends its headers and the first chunk of its body and waits inside the
    // object for the rest. A probe sent after each one is answered at once while the object has
    // room, and with 429 once it holds its bound.
    while held.len() < MAX_HELD {
        let mut stream = TcpStream::connect(server.addr).map_err(|e| e.to_string())?;
        let head = format!("POST {path} HTTP/1.1\r\nhost: {HOST}\r\nconnection: close\r\ntransfer-encoding: chunked\r\n\r\n1\r\nx\r\n");
        stream.write_all(head.as_bytes()).map_err(|e| e.to_string())?;
        held.push(stream);
        let response = server.send("GET", &probe, &[], b"")?;
        if response.status == 429 {
            refused = Some(response);
            break;
        }
        response.expect(401, "a probe while the object has room")?;
    }
    let refused = refused.ok_or_else(|| format!("no request was refused while {} were held", held.len()))?;
    if refused.header("retry-after") != Some(RETRY_AFTER_SECS.to_string().as_str()) {
        return Err(format!("the 429 response has retry-after {:?}", refused.header("retry-after")));
    }
    // Only held requests stay in the object, so the probe is refused only once the object holds
    // its bound of them. A held request that reached the object while it was full was refused too.
    // Ending every held request's body lets an admitted one leave the object; reading its response
    // waits until it has.
    let mut admitted = 0;
    for stream in &mut held {
        // A refused request's connection may be closed already.
        let _ = stream.write_all(b"0\r\n\r\n");
        let response = Response::read(stream)?;
        match response.status {
            401 => admitted += 1,
            429 => {}
            _ => return Err(format!("a held request got {}", response.describe())),
        }
    }
    if admitted != MAX_WAITING {
        return Err(format!("the probe was refused while the object held {admitted} requests, not {MAX_WAITING}"));
    }
    server.send("GET", &probe, &[], b"")?.expect(401, "a probe after the held requests left")
}

/// The names of the tables in the SQLite file at `path` other than the runtime's own.
fn tables(path: &Path) -> Result<BTreeSet<String>, String> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut stmt = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE '\\_cf\\_%' ESCAPE '\\' AND name NOT LIKE 'sqlite\\_%' ESCAPE '\\'")
        .map_err(|e| e.to_string())?;
    let names = stmt.query_map([], |row| row.get::<_, String>(0)).map_err(|e| e.to_string())?;
    names.collect::<Result<_, _>>().map_err(|e| e.to_string())
}

/// The vault id stored in the SQLite file at `path`.
fn stored_vault(path: &Path) -> Result<Vec<u8>, String> {
    let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| e.to_string())?;
    conn.query_row("SELECT vault FROM vault WHERE id = 0", [], |row| row.get(0)).map_err(|e| e.to_string())
}

/// The Durable Objects' SQLite files under `dir`, without the runtime's own `metadata.sqlite`.
fn object_files(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if path.is_dir() {
            object_files(&path, out)?;
        } else if path.extension().is_some_and(|e| e == "sqlite") && path.file_name().is_some_and(|n| n != "metadata.sqlite") {
            out.push(path);
        }
    }
    Ok(())
}

fn empty_vault_storage(storage: &Path) -> Check {
    let mut files = Vec::new();
    object_files(storage, &mut files)?;
    let [file] = files.as_slice() else {
        return Err(format!("expected one unknown vault object, found {}", files.len()));
    };
    let names = tables(file)?;
    if names.is_empty() { Ok(()) } else { Err(format!("the unknown vault's object holds tables {names:?}")) }
}

fn stored_tables(storage: &Path) -> Check {
    let mut files = Vec::new();
    object_files(storage, &mut files)?;
    let mut with_tables = Vec::new();
    for file in &files {
        let names = tables(file)?;
        if !names.is_empty() {
            with_tables.push((file, names));
        }
    }
    let [(file, names)] = with_tables.as_slice() else {
        return Err(format!("{} of {} objects hold tables: {with_tables:?}", with_tables.len(), files.len()));
    };
    let expected: BTreeSet<String> = VAULT_TABLES.iter().map(|t| t.to_string()).collect();
    if *names != expected {
        return Err(format!("the created vault's object holds the tables {names:?}"));
    }
    if stored_vault(file)? != CREATED.as_bytes() {
        return Err("the object that holds tables is not the created vault's".into());
    }
    // The never-created vault's object and the rollback object were each opened.
    if files.len() < 3 {
        return Err(format!("only {} objects were opened", files.len()));
    }
    Ok(())
}

#[cfg(test)]
mod lifecycle_tests {
    use super::*;

    #[test]
    fn stopping_an_already_exited_runtime_reports_its_status() -> Check {
        let binary = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = Command::new(binary).arg("--list").stdout(Stdio::null()).spawn().map_err(|e| e.to_string())?;
        let status = child.wait().map_err(|e| e.to_string())?;
        let mut runtime = Runtime { child, addr: SocketAddr::from(([127, 0, 0, 1], 0)) };
        assert_eq!(runtime.stop(), Err(format!("workerd exited unexpectedly with {status}")));
        Ok(())
    }

    #[test]
    fn startup_times_out_and_reaps_a_silent_runtime() -> Check {
        #[cfg(unix)]
        let mut command = {
            let mut command = Command::new("/bin/sh");
            command.args(["-c", "read -r worker_ready"]);
            command
        };
        #[cfg(windows)]
        let mut command = {
            let system_root = std::env::var_os("SystemRoot").ok_or("SystemRoot is missing")?;
            let mut command = Command::new(PathBuf::from(system_root).join("System32/cmd.exe"));
            command.args(["/D", "/Q", "/C", "set /p worker_ready="]);
            command
        };
        let child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|e| e.to_string())?;
        let mut runtime = Runtime { child, addr: SocketAddr::from(([127, 0, 0, 1], 0)) };
        let stdin = runtime.child.stdin.take().ok_or("the silent child has no input pipe")?;
        assert_eq!(runtime.child.try_wait().map_err(|e| e.to_string())?, None);

        // The silent child stays alive while stdin is open. Close the pipe as a fallback if the
        // startup handoff accidentally blocks, so such a regression cannot hang the test.
        let (done, fallback) = mpsc::sync_channel(1);
        let release_input = thread::spawn(move || {
            let _ = fallback.recv_timeout(Duration::from_secs(5));
            drop(stdin);
        });
        let result = runtime.wait_for_start(Duration::ZERO);
        let status = runtime.child.try_wait();
        let _ = done.send(());
        release_input.join().map_err(|_| "the input watchdog panicked")?;

        assert_eq!(result, Err(format!("waiting for workerd to listen: {}", mpsc::RecvTimeoutError::Timeout)));
        assert!(status.map_err(|e| e.to_string())?.is_some_and(expected_kill_status));
        Ok(())
    }
}
