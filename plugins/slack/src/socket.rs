//! Shared Socket Mode connection, acknowledgement, health and delivery loop.
use crate::{
    Error, Result,
    api::{self, Api},
};
use borgchart::plugin::State;
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{Shutdown, TcpStream, ToSocketAddrs},
    sync::{Mutex, mpsc},
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::IntoClientRequest};

const DELIVERY_INTERVAL: Duration = Duration::from_secs(15);
const PING_INTERVAL: Duration = Duration::from_secs(30);
const SILENCE_LIMIT: Duration = Duration::from_secs(90);
const CLOSE_LIMIT: Duration = Duration::from_secs(1);
const RECHECK_INTERVAL: Duration = Duration::from_secs(60);
const CONFIRMED_RECHECK_INTERVAL: Duration = Duration::from_secs(900);
const REOPEN_PAUSE: Duration = Duration::from_secs(2);

#[derive(Default)]
struct Recheck {
    deadline: Option<Instant>,
    readings: u8,
}
impl Recheck {
    fn hello(&mut self, elevated: bool, now: Instant) -> bool {
        if !elevated {
            *self = Self::default();
        } else if self.deadline.is_none() {
            self.readings = (self.readings + 1).min(3);
            let interval = match self.readings {
                3 => CONFIRMED_RECHECK_INTERVAL,
                _ => RECHECK_INTERVAL,
            };
            self.deadline = Some(now + interval);
        }
        self.readings == 3
    }

    fn due(&mut self, has_hello: bool, now: Instant) -> bool {
        if !has_hello || self.deadline.is_none_or(|deadline| now < deadline) {
            return false;
        }
        // The next hello counts even if a replacement fails before sending it.
        self.deadline = None;
        true
    }
}
pub(crate) enum Event {
    Journaled,
    Duplicate,
    Ignored,
}
#[derive(Default)]
pub(crate) struct Health {
    hello: bool,
    connection: String,
    pub(crate) delivery: String,
    pub(crate) reaction: String,
    catch_up: String,
    ignored: usize,
}
impl Health {
    pub(crate) fn write(&self, files: &State) -> Result<()> {
        let errors = [&self.delivery, &self.reaction, &self.catch_up];
        let ok = self.connection.is_empty() && errors.iter().all(|e| e.is_empty());
        let state = if self.connection.is_empty() {
            "listening"
        } else {
            &self.connection
        };
        let ignored = format!("{} ignored", self.ignored);
        let detail = [state, &ignored]
            .into_iter()
            .chain(errors.map(String::as_str))
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>();
        files.health(ok, &api::safe(&detail.join("; ")))?;
        Ok(())
    }
}
fn finish_close(socket: &mut WebSocket<impl Read + Write>, stream: &TcpStream) {
    let deadline = Instant::now() + CLOSE_LIMIT;
    std::thread::scope(|scope| {
        let (closed, wait) = mpsc::channel::<()>();
        // An I/O timeout restarts on progress. Shut down the transport at the
        // deadline even if the peer keeps sending data without closing.
        if std::thread::Builder::new()
            .spawn_scoped(scope, move || {
                if wait.recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    == Err(mpsc::RecvTimeoutError::Timeout)
                {
                    let _ = stream.shutdown(Shutdown::Both);
                }
            })
            .is_err()
        {
            return;
        }
        if socket.close(None).is_ok() {
            while Instant::now() < deadline && socket.read().is_ok() {}
        }
        drop(closed);
    });
}
fn connection(
    api: &Api,
    files: &State,
    event: &impl Fn(&Value) -> Result<Event>,
    hello: &impl Fn() -> Result<bool>,
    wake: &mpsc::Sender<()>,
    health: &Mutex<Health>,
    recheck: &mut Recheck,
) -> Result<bool> {
    let error =
        || Error::failure("Socket Mode connection failed; check connectivity and app access");
    let opened = api.call_with(
        "apps.connections.open",
        json!({}),
        true,
        &api::var("SLACK_APP_TOKEN"),
        false,
    )?;
    let url = opened["url"].as_str().ok_or_else(error)?;
    let request = url.into_client_request().map_err(|_| error())?;
    let scheme = request.uri().scheme_str().unwrap_or("");
    if scheme != "wss" && !(scheme == "ws" && std::env::var_os("SLACK_API_BASE").is_some()) {
        return Err(error());
    }
    let host = request.uri().host().ok_or_else(error)?;
    let port = request
        .uri()
        .port_u16()
        .unwrap_or(if scheme == "wss" { 443 } else { 80 });
    let address = (host, port).to_socket_addrs()?.next().ok_or_else(error)?;
    let stream = TcpStream::connect_timeout(&address, PING_INTERVAL)?;
    stream.set_read_timeout(Some(PING_INTERVAL))?;
    stream.set_write_timeout(Some(PING_INTERVAL))?;
    let (mut socket, _) = tungstenite::client_tls(request, &stream).map_err(|_| error())?;
    #[cfg(not(test))]
    let (now, wait) = (Instant::now, std::thread::sleep);
    #[cfg(test)]
    let (now, wait) = (tests::now, tests::wait);
    let mut last_frame = now();
    let mut has_hello = false;
    let controlled_recheck = loop {
        if recheck.due(has_hello, now()) {
            break true;
        }
        let frame = match socket.read() {
            Ok(frame) => frame,
            Err(tungstenite::Error::Io(e))
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
                ) && now() - last_frame < SILENCE_LIMIT =>
            {
                socket
                    .send(Message::Ping(vec![].into()))
                    .map_err(|_| error())?;
                continue;
            }
            Err(_) => return Ok(false),
        };
        last_frame = now();
        let Message::Text(text) = frame else {
            if frame.is_close() {
                return Ok(false);
            }
            socket.flush().map_err(|_| error())?;
            continue;
        };
        let envelope: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        if envelope["type"] == "disconnect" {
            break false;
        }
        if envelope["type"] == "hello" {
            let elevated = envelope["num_connections"].as_u64().unwrap_or(1) > 1;
            let confirmed = recheck.hello(elevated, last_frame);
            has_hello = true;
            let mut status = health.lock().unwrap();
            status.hello = true;
            status.connection = if confirmed {
                "Slack repeatedly reported elevated Socket Mode connection counts; check for another listener".into()
            } else {
                String::new()
            };
            status.write(files)?;
            drop(status);
            let catch_up = match hello() {
                Ok(queued) => {
                    if queued {
                        let _ = wake.send(());
                    }
                    String::new()
                }
                Err(error) => format!("catch-up failed: {error}"),
            };
            let mut status = health.lock().unwrap();
            status.catch_up = catch_up;
            status.write(files)?;
        }
        let Some(id) = envelope["envelope_id"].as_str() else {
            continue;
        };
        let mut status = health.lock().unwrap();
        let outcome = event(&envelope)?;
        if matches!(outcome, Event::Ignored) {
            status.ignored += 1;
            status.write(files)?;
        }
        socket
            .send(Message::text(json!({"envelope_id":id}).to_string()))
            .map_err(|_| error())?;
        drop(status);
        if matches!(outcome, Event::Journaled) {
            let _ = wake.send(());
        }
    };
    finish_close(&mut socket, &stream);
    drop(socket);
    drop(stream);
    if controlled_recheck {
        wait(REOPEN_PAUSE);
    }
    Ok(true)
}
pub(crate) fn run(
    api: &Api,
    files: &State,
    once: bool,
    event: impl Fn(&Value) -> Result<Event>,
    hello: impl Fn() -> Result<bool>,
    deliver: impl Fn(&Mutex<Health>) -> Result<()> + Send,
) -> Result<()> {
    let health = Mutex::new(Health {
        connection: "connecting".into(),
        ..Health::default()
    });
    std::thread::scope(|scope| {
        let (wake, receiver) = mpsc::channel();
        let health = &health;
        let worker = scope.spawn(move || {
            loop {
                if let Err(error) = deliver(health) {
                    let mut status = health.lock().unwrap();
                    status.delivery = error.to_string();
                    let _ = status.write(files);
                }
                if let Err(mpsc::RecvTimeoutError::Disconnected) =
                    receiver.recv_timeout(DELIVERY_INTERVAL)
                {
                    break;
                }
            }
        });
        let mut backoff = 1;
        let mut recheck = Recheck::default();
        let result = loop {
            health.lock().unwrap().hello = false;
            let result = connection(api, files, &event, &hello, &wake, health, &mut recheck);
            if health.lock().unwrap().hello {
                backoff = 1;
            }
            if matches!(result, Ok(true)) {
                backoff = 1;
                continue;
            }
            if !once || result.is_err() {
                let mut status = health.lock().unwrap();
                status.connection = match &result {
                    Err(e) => format!("Socket Mode disconnected: {e}; reconnecting"),
                    Ok(_) => "Socket Mode disconnected; reconnecting".into(),
                };
                let _ = status.write(files);
            }
            if once {
                break result.map(|_| ());
            }
            std::thread::sleep(Duration::from_secs(backoff));
            backoff = (backoff * 2).min(60);
        };
        drop(wake);
        worker
            .join()
            .map_err(|_| Error::failure("delivery worker stopped; restart the listener"))?;
        result
    })
}

pub(crate) fn auth(api: &Api, files: &State, once: bool) -> Result<Value> {
    let mut backoff = 1;
    loop {
        match api.call("auth.test", json!({}), false) {
            Ok(auth) => return Ok(auth),
            Err(error) if once => return Err(error),
            Err(_) => files.health(false, "cannot identify bot; check Slack access; retrying")?,
        }
        std::thread::sleep(Duration::from_secs(backoff));
        backoff = (backoff * 2).min(60);
    }
}

#[cfg(test)]
#[path = "socket_tests.rs"]
pub(crate) mod tests;
