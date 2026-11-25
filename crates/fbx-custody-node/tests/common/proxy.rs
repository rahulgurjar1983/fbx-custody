//! The node RPC proxy (spec 3a-3 section 9): a pass-through HTTP proxy in front of a real
//! bitcoind's RPC port. It forwards every request to bitcoind unchanged and decides nothing; a test
//! can hold a named method until it releases it or lets one request of it through, drop it
//! unanswered before bitcoind sees it, or let bitcoind answer it and lose the answer, and wait for
//! each request to arrive or be answered. One hook changes an answer:
//! `mark_incomplete` sets `completed` false in the next real answer of a method, as Core's answer
//! for an aborted `scanblocks` reads.

use std::collections::{BTreeMap, BTreeSet};
use std::pin::pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;

const WAIT_BOUND: Duration = Duration::from_mins(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Arrived,
    Answered,
    Dropped,
    Lost,
}

#[derive(Debug, Clone)]
pub struct Event {
    pub method: String,
    pub params: Value,
    pub step: Step,
    pub at: Instant,
    /// The proxy's count of accepted connections when the one this event came on was accepted:
    /// 1 for the first.
    pub connection: usize,
}

#[derive(Default)]
struct State {
    events: Vec<Event>,
    held: BTreeSet<String>,
    turns: BTreeMap<String, usize>,
    dropped: BTreeSet<String>,
    lost: BTreeSet<String>,
    incomplete: BTreeSet<String>,
    connections: usize,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Notify,
}

impl Shared {
    fn record(&self, connection: usize, method: &str, params: &Value, step: Step) {
        self.state
            .lock()
            .expect("the proxy state")
            .events
            .push(Event {
                method: method.to_owned(),
                params: params.clone(),
                step,
                at: Instant::now(),
                connection,
            });
        self.changed.notify_waiters();
    }

    async fn take_turn(&self, method: &str) {
        loop {
            let mut changed = pin!(self.changed.notified());
            changed.as_mut().enable();
            {
                let mut state = self.state.lock().expect("the proxy state");
                if !state.held.contains(method) {
                    return;
                }
                if let Some(turns) = state.turns.get_mut(method)
                    && *turns > 0
                {
                    *turns -= 1;
                    return;
                }
            }
            changed.await;
        }
    }

    async fn until(&self, done: impl Fn(&State) -> bool) {
        loop {
            let mut changed = pin!(self.changed.notified());
            changed.as_mut().enable();
            if done(&self.state.lock().expect("the proxy state")) {
                return;
            }
            changed.await;
        }
    }
}

pub struct Proxy {
    pub url: String,
    shared: Arc<Shared>,
}

impl Proxy {
    pub async fn start(target: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("the proxy listens");
        let url = format!(
            "http://{}",
            listener.local_addr().expect("the proxy's address")
        );
        let shared = Arc::new(Shared::default());
        let http = reqwest::Client::new();
        let target = target.trim_end_matches('/').to_owned();
        let serving = Arc::clone(&shared);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let connection = {
                    let mut state = serving.state.lock().expect("the proxy state");
                    state.connections += 1;
                    state.connections
                };
                tokio::spawn(serve(
                    connection,
                    stream,
                    target.clone(),
                    http.clone(),
                    Arc::clone(&serving),
                ));
            }
        });
        Self { url, shared }
    }

    pub fn hold(&self, method: &str) {
        self.shared
            .state
            .lock()
            .expect("the proxy state")
            .held
            .insert(method.to_owned());
        self.shared.changed.notify_waiters();
    }

    pub fn release(&self, method: &str) {
        self.shared
            .state
            .lock()
            .expect("the proxy state")
            .held
            .remove(method);
        self.shared.changed.notify_waiters();
    }

    pub fn let_through(&self, method: &str) {
        *self
            .shared
            .state
            .lock()
            .expect("the proxy state")
            .turns
            .entry(method.to_owned())
            .or_insert(0) += 1;
        self.shared.changed.notify_waiters();
    }

    pub fn mark_incomplete(&self, method: &str) {
        self.shared
            .state
            .lock()
            .expect("the proxy state")
            .incomplete
            .insert(method.to_owned());
    }

    pub fn drop_unanswered(&self, method: &str) {
        self.shared
            .state
            .lock()
            .expect("the proxy state")
            .dropped
            .insert(method.to_owned());
    }

    pub fn lose_answer(&self, method: &str) {
        self.shared
            .state
            .lock()
            .expect("the proxy state")
            .lost
            .insert(method.to_owned());
    }

    pub fn forward(&self, method: &str) {
        let mut state = self.shared.state.lock().expect("the proxy state");
        state.dropped.remove(method);
        state.lost.remove(method);
    }

    pub fn count(&self, method: &str, step: Step) -> usize {
        count(
            &self.shared.state.lock().expect("the proxy state"),
            method,
            step,
        )
    }

    /// The TCP connections it has accepted.
    pub fn connections(&self) -> usize {
        self.shared
            .state
            .lock()
            .expect("the proxy state")
            .connections
    }

    pub fn events(&self) -> Vec<Event> {
        self.shared
            .state
            .lock()
            .expect("the proxy state")
            .events
            .clone()
    }

    pub async fn reached(&self, method: &str, step: Step, nth: usize) -> Event {
        tokio::time::timeout(
            WAIT_BOUND,
            self.shared.until(|state| count(state, method, step) >= nth),
        )
        .await
        .unwrap_or_else(|_| panic!("{method} {step:?} #{nth} never came"));
        self.events()
            .into_iter()
            .filter(|e| e.method == method && e.step == step)
            .nth(nth - 1)
            .expect("the event")
    }
}

fn count(state: &State, method: &str, step: Step) -> usize {
    state
        .events
        .iter()
        .filter(|e| e.method == method && e.step == step)
        .count()
}

async fn serve(
    connection: usize,
    stream: TcpStream,
    target: String,
    http: reqwest::Client,
    shared: Arc<Shared>,
) {
    let mut reader = BufReader::new(stream);
    loop {
        let mut request = String::new();
        if reader.read_line(&mut request).await.unwrap_or(0) == 0 {
            return;
        }
        let path = request
            .split_whitespace()
            .nth(1)
            .expect("a request path")
            .to_owned();
        let mut length = 0usize;
        let mut auth = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).await.unwrap_or(0) == 0 {
                return;
            }
            let line = line.trim_end();
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').expect("a header");
            match name.trim().to_ascii_lowercase().as_str() {
                "content-length" => length = value.trim().parse().expect("a length"),
                "authorization" => auth = Some(value.trim().to_owned()),
                _ => {}
            }
        }
        let mut body = vec![0; length];
        reader
            .read_exact(&mut body)
            .await
            .expect("the request body");
        let call: Value = serde_json::from_slice(&body).expect("a JSON-RPC request");
        let method = call["method"].as_str().expect("a method").to_owned();
        let params = call["params"].clone();
        shared.record(connection, &method, &params, Step::Arrived);
        shared.take_turn(&method).await;
        if shared
            .state
            .lock()
            .expect("the proxy state")
            .dropped
            .contains(&method)
        {
            shared.record(connection, &method, &params, Step::Dropped);
            return;
        }
        let mut forwarded = http
            .post(format!("{target}{path}"))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body);
        if let Some(auth) = auth {
            forwarded = forwarded.header(reqwest::header::AUTHORIZATION, auth);
        }
        let answer = forwarded.send().await.expect("bitcoind answers");
        let status = answer.status();
        let mut bytes = answer.bytes().await.expect("bitcoind's answer").to_vec();
        if shared
            .state
            .lock()
            .expect("the proxy state")
            .lost
            .contains(&method)
        {
            shared.record(connection, &method, &params, Step::Lost);
            return;
        }
        if shared
            .state
            .lock()
            .expect("the proxy state")
            .incomplete
            .remove(&method)
        {
            let mut reply: Value = serde_json::from_slice(&bytes).expect("a JSON-RPC answer");
            reply["result"]["completed"] = Value::Bool(false);
            bytes = serde_json::to_vec(&reply).expect("the answer encodes");
        }
        let head = format!(
            "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            status.as_u16(),
            status.canonical_reason().unwrap_or("Status"),
            bytes.len()
        );
        let stream = reader.get_mut();
        if stream.write_all(head.as_bytes()).await.is_err()
            || stream.write_all(&bytes).await.is_err()
        {
            return;
        }
        shared.record(connection, &method, &params, Step::Answered);
    }
}
