//! Drive the shared loop over offline sockets while advancing a synthetic clock.
use super::{Listener, socket, support::Harness, wait_until};
use borgchart::plugin::State;
use brg_slack::api::Api;
use serde_json::{Value, json};
use std::{
    fs,
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};
use tungstenite::{Message, WebSocket};

const NAME: &str = "rechecks::controlled_rechecks_keep_acknowledging_and_publish_persistent_counts";
type Peer = WebSocket<TcpStream>;

struct Scenario {
    child: Listener,
    server: TcpListener,
    harness: Harness,
}

impl Scenario {
    fn new() -> Self {
        let harness = Harness::new();
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        server.set_nonblocking(true).unwrap();
        harness.slack.lock().unwrap().socket_url =
            format!("ws://{}/", server.local_addr().unwrap());
        let dir = harness.dir.path();
        fs::write(dir.join("clock"), "0").unwrap();
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME])
            .env_clear()
            .envs(&harness.env)
            .env(socket::tests::CLOCK_DIR, dir)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            child: Listener(child),
            server,
            harness,
        }
    }

    fn dir(&self) -> &Path {
        self.harness.dir.path()
    }

    fn advance_to(&self, seconds: u64) {
        // The child may read the clock at any point between frames.
        fs::write(self.dir().join("next-clock"), seconds.to_string()).unwrap();
        fs::rename(self.dir().join("next-clock"), self.dir().join("clock")).unwrap();
    }

    fn connect(&mut self, at: u64, expect_pause: bool) -> Peer {
        let pause = self.dir().join("pause");
        let mut paused = false;
        let mut accepted = None;
        wait_until(|| {
            // Release the test clock's pause only after handling the preceding close.
            if let Ok(duration) = fs::read_to_string(&pause) {
                assert!(expect_pause && !paused, "unexpected reopen pause");
                assert_eq!(duration, "2000000000", "reopen pause must be two seconds");
                fs::remove_file(&pause).unwrap();
                self.child
                    .0
                    .stdin
                    .as_mut()
                    .unwrap()
                    .write_all(&[0])
                    .unwrap();
                paused = true;
            }
            match self.server.accept() {
                Ok((stream, _)) => {
                    accepted = Some(stream);
                    true
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => false,
                Err(error) => panic!("{error}"),
            }
        });
        assert_eq!(paused, expect_pause, "controlled reopen skipped its pause");
        // The client cannot enter the newly opened read loop until the upgrade.
        self.advance_to(at);
        let stream = accepted.unwrap();
        stream.set_nonblocking(false).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        tungstenite::accept(stream).unwrap()
    }

    fn health(&self, ok: bool) {
        assert_eq!(self.harness.state("health.json")["ok"], ok);
    }

    fn recheck(&self, mut peer: Peer, deadline: u64, ok: bool) {
        self.advance_to(deadline - 1);
        acknowledge(&mut peer, "before-deadline");
        self.advance_to(deadline);
        // Wake a read that may have started just before the deadline advanced.
        peer.send(Message::Ping(vec![].into())).unwrap();
        self.close(peer, ok);
    }

    fn close(&self, mut peer: Peer, ok: bool) {
        let mut message = peer.read().expect("listener did not start a close");
        if message.is_pong() {
            message = peer
                .read()
                .expect("listener did not close after the deadline");
        }
        assert!(message.is_close(), "expected a close, received {message:?}");
        self.health(ok);
        let _ = peer.flush();
    }

    fn finish(mut self, mut peer: Peer, opens: usize) {
        self.advance_to(10_000);
        ping(&mut peer);
        self.health(true);
        peer.close(None).unwrap();
        wait_until(|| self.child.0.try_wait().unwrap().is_some());
        let status = self.child.0.wait().unwrap();
        let mut output = String::new();
        self.child
            .0
            .stdout
            .take()
            .unwrap()
            .read_to_string(&mut output)
            .unwrap();
        assert!(status.success(), "{output}");
        assert_eq!(self.harness.slack.lock().unwrap().opens.len(), opens);
    }
}

fn send(peer: &mut Peer, envelope: Value) {
    peer.send(Message::text(envelope.to_string())).unwrap();
}

fn hello(peer: &mut Peer, count: u64) {
    send(peer, json!({"type":"hello","num_connections":count}));
}

fn acknowledge(peer: &mut Peer, id: &str) {
    send(peer, json!({"type":"events_api","envelope_id":id}));
    let reply = peer.read().expect("listener did not acknowledge the event");
    let ack: Value = serde_json::from_str(reply.to_text().unwrap()).unwrap();
    assert_eq!(ack["envelope_id"], id);
}

fn ping(peer: &mut Peer) {
    peer.send(Message::Ping(vec![].into())).unwrap();
    let reply = peer.read().unwrap();
    assert!(reply.is_pong(), "expected pong, received {reply:?}");
}

#[test]
fn controlled_rechecks_keep_acknowledging_and_publish_persistent_counts() {
    if std::env::var_os(socket::tests::CLOCK_DIR).is_some() {
        socket::run(
            &Api::default(),
            &State::from_env().unwrap(),
            true,
            |_| Ok(socket::Event::Journaled),
            || Ok(false),
            |_| Ok(()),
        )
        .unwrap();
        return;
    }

    for persistent in [false, true] {
        let mut scenario = Scenario::new();
        let mut peer = scenario.connect(0, false);
        hello(&mut peer, 2);
        acknowledge(&mut peer, "initial");
        scenario.health(true);
        scenario.recheck(peer, 60, true);

        let mut peer = scenario.connect(62, true);
        hello(&mut peer, 2);
        acknowledge(&mut peer, "first-recheck");
        scenario.health(true);
        scenario.recheck(peer, 122, true);

        let mut peer = scenario.connect(124, true);
        if persistent {
            hello(&mut peer, 2);
            acknowledge(&mut peer, "second-recheck");
            scenario.health(false);
            scenario.recheck(peer, 1024, false);
            peer = scenario.connect(1026, true);
        }
        hello(&mut peer, 1);
        acknowledge(&mut peer, "cleared");
        scenario.health(true);
        scenario.finish(peer, if persistent { 4 } else { 3 });
    }

    let mut scenario = Scenario::new();
    let mut peer = scenario.connect(0, false);
    hello(&mut peer, 2);
    acknowledge(&mut peer, "before-refresh");
    scenario.advance_to(30);
    send(
        &mut peer,
        json!({"type":"disconnect","reason":"refresh_requested"}),
    );
    scenario.close(peer, true);

    let mut peer = scenario.connect(60, false);
    // The deadline passed during the refresh, but the replacement owes a hello.
    ping(&mut peer);
    hello(&mut peer, 2);
    scenario.close(peer, true);

    let mut peer = scenario.connect(62, true);
    hello(&mut peer, 1);
    acknowledge(&mut peer, "after-refresh");
    scenario.finish(peer, 3);
}
