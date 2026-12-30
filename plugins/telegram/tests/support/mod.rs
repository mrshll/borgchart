//! Run the installed interface against a local Bot API and a recording brg.
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Child, Command, Output},
    sync::{Arc, Mutex, mpsc},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const TOKEN: &str = "123456:fictional-telegram-token";
pub const GROUP: i64 = -100200300;
pub const USER: i64 = 500000000042;
pub const BOT: i64 = 123456;

pub struct Reply {
    pub status: u16,
    pub body: Value,
    pub location: Option<String>,
    pub delay: Duration,
    pub body_delay: Duration,
    pub truncate_body: bool,
    release: Option<mpsc::Receiver<()>>,
}
impl Reply {
    pub fn ok(result: Value) -> Self {
        Self {
            status: 200,
            body: json!({"ok": true, "result": result}),
            location: None,
            delay: Duration::ZERO,
            body_delay: Duration::ZERO,
            truncate_body: false,
            release: None,
        }
    }
    pub fn error(status: u16) -> Self {
        Self {
            status,
            body: json!({"ok": false, "error_code": status, "description": TOKEN}),
            location: None,
            delay: Duration::ZERO,
            body_delay: Duration::ZERO,
            truncate_body: false,
            release: None,
        }
    }
}

#[derive(Default)]
pub struct BotApi {
    pub auth: VecDeque<Reply>,
    pub updates: VecDeque<Reply>,
    pub writes: VecDeque<Reply>,
    pub calls: Vec<(String, Value, Instant)>,
    pub hold_empty_polls: bool,
    pub first_extended_poll: Option<Instant>,
}

pub struct Fake {
    pub dir: tempfile::TempDir,
    pub api: Arc<Mutex<BotApi>>,
    pub addr: SocketAddr,
    stop: Arc<std::sync::atomic::AtomicBool>,
    server: Option<JoinHandle<()>>,
}
impl Fake {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir(dir.path().join("state")).unwrap();
        let brg = dir.path().join("brg");
        fs::write(&brg, "#!/bin/sh\nprintf '%s\\0' \"$@\" >> \"$TELEGRAM_TEST_ROOT/sends\"\nprintf '\\0' >> \"$TELEGRAM_TEST_ROOT/sends\"\n[ ! -f \"$TELEGRAM_TEST_ROOT/fail-bus\" ]\n").unwrap();
        fs::set_permissions(&brg, fs::Permissions::from_mode(0o700)).unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let api = Arc::new(Mutex::new(BotApi::default()));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let (shared, stopped) = (api.clone(), stop.clone());
        let server = thread::spawn(move || {
            while !stopped.load(std::sync::atomic::Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let _ = handle(stream, &shared);
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
        Self {
            dir,
            api,
            addr,
            stop,
            server: Some(server),
        }
    }
    pub fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_brg-telegram"));
        self.configure(command.args(args));
        command
    }
    // Block the atomic write's scratch file while leaving the record itself
    // readable or absent. exec preserves the PID used in the scratch filename.
    pub fn with_blocked_write(&self, name: &str, args: &[&str]) -> Command {
        let mut command = Command::new("/bin/sh");
        command
            .args([
                "-c",
                r#"mkdir "$BORGCHART_STATE_DIR/.$1.$$.tmp" || exit 125; shift; exec "$@""#,
                "block-write",
                name,
                env!("CARGO_BIN_EXE_brg-telegram"),
            ])
            .args(args);
        self.configure(&mut command);
        command
    }
    pub fn unblock_write(&self, name: &str, listener: &Running) {
        fs::remove_dir(self.path(&format!(".{name}.{}.tmp", listener.0.id()))).unwrap();
    }
    fn configure(&self, command: &mut Command) {
        command.env_clear().envs([
            ("TELEGRAM_BOT_TOKEN", TOKEN.to_owned()),
            ("TELEGRAM_MENTION_USERS", USER.to_string()),
            ("TELEGRAM_POST_CHATS", format!("{GROUP}, {USER}")),
            ("TELEGRAM_API_BASE", format!("http://{}", self.addr)),
            (
                "BORGCHART_BIN",
                self.dir.path().join("brg").display().to_string(),
            ),
            ("BORGCHART_STATE_DIR", self.path("").display().to_string()),
            ("BORGCHART_DELIVER_TO", "example/lead".into()),
            ("TELEGRAM_TEST_ROOT", self.dir.path().display().to_string()),
        ]);
    }
    pub fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }
    pub fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join("state").join(name)
    }
    pub fn enqueue(&self, updates: Vec<Value>) {
        self.api
            .lock()
            .unwrap()
            .updates
            .push_back(Reply::ok(json!(updates)));
    }
    pub fn hold_poll(&self, mut reply: Reply) -> mpsc::Sender<()> {
        let (release, wait) = mpsc::channel();
        reply.release = Some(wait);
        self.api.lock().unwrap().updates.push_back(reply);
        release
    }
    pub fn sends(&self) -> Vec<Vec<String>> {
        fs::read_to_string(self.dir.path().join("sends"))
            .unwrap_or_default()
            .split("\0\0")
            .filter(|record| !record.is_empty())
            .map(|record| record.split('\0').map(str::to_owned).collect())
            .collect()
    }
    pub fn calls(&self, method: &str) -> Vec<(Value, Instant)> {
        self.api
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|(name, _, _)| name == method)
            .map(|(_, data, stamp)| (data.clone(), *stamp))
            .collect()
    }
    pub fn files(&self) -> String {
        fs::read_dir(self.path(""))
            .unwrap()
            .map(|entry| fs::read_to_string(entry.unwrap().path()).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n")
    }
    pub fn health(&self) -> Value {
        fs::read(self.path("health.json"))
            .ok()
            .and_then(|data| serde_json::from_slice(&data).ok())
            .unwrap_or_default()
    }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let result = self.server.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn handle(mut stream: TcpStream, api: &Mutex<BotApi>) -> std::io::Result<()> {
    stream.set_read_timeout(Some(Duration::from_secs(3)))?;
    let mut reader = BufReader::new(&mut stream);
    let mut line = String::new();
    if reader.read_line(&mut line)? == 0 {
        return Ok(());
    }
    let path = line.split_ascii_whitespace().nth(1).unwrap();
    let method = path
        .strip_prefix(&format!("/bot{TOKEN}/"))
        .unwrap_or(path)
        .to_owned();
    let mut len = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            len = value.trim().parse().unwrap();
        }
    }
    let mut bytes = vec![0; len];
    reader.read_exact(&mut bytes)?;
    let params: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let response = {
        let mut api = api.lock().unwrap();
        let now = Instant::now();
        let response = match method.as_str() {
            "getMe" => api.auth.pop_front().unwrap_or_else(|| {
                Reply::ok(json!({"id":BOT,"username":"ExampleHelperBot","is_bot":true}))
            }),
            "getUpdates" => api.updates.pop_front().unwrap_or_else(|| {
                let mut reply = Reply::ok(json!([]));
                reply.delay = if api.hold_empty_polls {
                    let mut timeout = params["timeout"].as_u64().unwrap();
                    let previous = api
                        .calls
                        .iter()
                        .rev()
                        .find(|(name, _, _)| name == "getUpdates");
                    // Telegram can hold a repeated short poll for three seconds.
                    if timeout < 3
                        && previous.is_some_and(|(_, args, at)| {
                            args["offset"] == params["offset"]
                                && now.duration_since(*at) < Duration::from_secs(3)
                        })
                    {
                        timeout = 3;
                        api.first_extended_poll.get_or_insert(now);
                    }
                    Duration::from_secs(timeout) + Duration::from_millis(300)
                } else {
                    Duration::from_millis(35)
                };
                reply
            }),
            _ => api
                .writes
                .pop_front()
                .unwrap_or_else(|| Reply::ok(Value::Bool(true))),
        };
        api.calls.push((method, params, now));
        response
    };
    if let Some(release) = response.release {
        let _ = release.recv();
    }
    thread::sleep(response.delay);
    let body = response.body.to_string();
    write!(
        stream,
        "HTTP/1.1 {} Fake\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: {}\r\n",
        response.status,
        body.len()
    )?;
    if let Some(location) = response.location {
        write!(stream, "Location: {location}\r\n")?;
    }
    write!(stream, "\r\n")?;
    thread::sleep(response.body_delay);
    if response.truncate_body {
        return Ok(());
    }
    write!(stream, "{body}")
}

pub fn private(update: i64, message: i32, text: &str) -> Value {
    json!({"update_id":update, "message":{"message_id":message, "from":{"id":USER,"is_bot":false}, "chat":{"id":USER,"type":"private"},"text":text}})
}

pub fn group(update: i64, message: i32, text: &str) -> Value {
    let mut item = private(update, message, text);
    item["message"]["chat"] = json!({"id":GROUP,"type":"supergroup"});
    item
}

pub fn check(output: Output) -> String {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

pub fn failure(output: Output) -> String {
    assert!(!output.status.success());
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(!text.contains(TOKEN), "{text}");
    text
}

pub fn until(seconds: u64, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while !ready() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fake integration"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

pub struct Running(pub Child);
impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
