#![doc = "Fault injection proxy for provider tests."]

use serde_json::Value;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

#[derive(Clone)]
pub enum Fault {
    None,
    Delay(&'static str, Duration),
    Hold(&'static str),
    Drop(&'static str),
    Rewrite(&'static str, Value),
    Stale(Value),
    RewriteTag(&'static str, Value),
}

pub struct Proxy {
    url: String,
    stop: Arc<AtomicBool>,
    fault: Arc<Mutex<Fault>>,
    held: Arc<AtomicUsize>,
    release: Arc<AtomicBool>,
}

impl Proxy {
    pub fn start(upstream: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let fault = Arc::new(Mutex::new(Fault::None));
        let upstream = upstream.trim_start_matches("http://").to_owned();
        let thread_stop = Arc::clone(&stop);
        let thread_fault = Arc::clone(&fault);
        let held = Arc::new(AtomicUsize::new(0));
        let release = Arc::new(AtomicBool::new(false));
        let thread_held = Arc::clone(&held);
        let thread_release = Arc::clone(&release);
        thread::spawn(move || {
            while !thread_stop.load(Ordering::SeqCst) {
                if let Ok((stream, _)) = listener.accept() {
                    let fault = Arc::clone(&thread_fault);
                    let upstream = upstream.clone();
                    let held = Arc::clone(&thread_held);
                    let release = Arc::clone(&thread_release);
                    thread::spawn(move || serve(stream, &upstream, &fault, &held, &release));
                } else {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        });
        Self {
            url,
            stop,
            fault,
            held,
            release,
        }
    }
    pub fn url(&self) -> String {
        self.url.clone()
    }
    pub fn set(&self, fault: Fault) {
        *self.fault.lock().unwrap() = fault;
    }
    pub fn held(&self) -> usize {
        self.held.load(Ordering::SeqCst)
    }
    pub fn release(&self) {
        self.release.store(true, Ordering::SeqCst);
    }
}
impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        self.release.store(true, Ordering::SeqCst);
    }
}

fn read_message(stream: &mut TcpStream) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut buf = [0; 4096];
    loop {
        let n = stream.read(&mut buf).unwrap();
        if n == 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n]);
        if let Some(end) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
            let headers = String::from_utf8_lossy(&bytes[..end]);
            let len = headers
                .lines()
                .find_map(|line| {
                    line.split_once(':').and_then(|(k, v)| {
                        k.eq_ignore_ascii_case("content-length")
                            .then(|| v.trim().parse::<usize>().unwrap())
                    })
                })
                .unwrap_or(0);
            if bytes.len() >= end.checked_add(4).and_then(|n| n.checked_add(len)).unwrap() {
                break;
            }
        }
    }
    bytes
}
fn serve(
    mut stream: TcpStream,
    upstream: &str,
    fault: &Mutex<Fault>,
    held: &AtomicUsize,
    release: &AtomicBool,
) {
    let request = read_message(&mut stream);
    let Some(end) = request.windows(4).position(|w| w == b"\r\n\r\n") else {
        return;
    };
    let body: Value = serde_json::from_slice(&request[end.checked_add(4).unwrap()..]).unwrap();
    let method = body["method"].as_str().unwrap();
    let action = fault.lock().unwrap().clone();
    match &action {
        Fault::Drop(m) if *m == method => return,
        Fault::Delay(m, duration) if *m == method => thread::sleep(*duration),
        Fault::Hold(m) if *m == method => {
            held.fetch_add(1, Ordering::SeqCst);
            while !release.load(Ordering::SeqCst) {
                thread::sleep(Duration::from_millis(1));
            }
        }
        Fault::Stale(value) if method == "eth_getBlockByNumber" && body["params"][0] != "0x0" => {
            let body =
                serde_json::json!({"jsonrpc":"2.0", "id":body["id"], "result":value}).to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            return;
        }
        Fault::RewriteTag(tag, value)
            if method == "eth_getBlockByNumber" && body["params"][0] == *tag =>
        {
            let body =
                serde_json::json!({"jsonrpc":"2.0", "id":body["id"], "result":value}).to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            return;
        }
        Fault::Rewrite(m, value) if *m == method => {
            let body =
                serde_json::json!({"jsonrpc":"2.0", "id":body["id"], "result":value}).to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            return;
        }
        _ => {}
    }
    if let Ok(mut target) = TcpStream::connect(upstream) {
        let _ = target.write_all(&request);
        let response = closing(read_message(&mut target));
        let _ = stream.write_all(&response);
    }
}

fn closing(mut response: Vec<u8>) -> Vec<u8> {
    if let Some(status_end) = response.windows(2).position(|w| w == b"\r\n") {
        let at = status_end.checked_add(2).unwrap();
        response.splice(at..at, b"Connection: close\r\n".iter().copied());
    }
    response
}

pub async fn rpc(url: &str, method: &str, params: Value) -> Value {
    reqwest::Client::new()
        .post(url)
        .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["result"]
        .clone()
}
