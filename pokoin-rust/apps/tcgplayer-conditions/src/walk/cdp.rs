//! Thin CDP client for the walk's own tab, ported from the sync box's client.
//!
//! The websocket is accepted only when its host is loopback, and so is the
//! endpoint the tab is opened through: the walk talks to a Chrome that is
//! already running and never launches one. On top of the sync box client this
//! adds the two things a price capture needs — the `Network.*` events the page
//! produced and `Network.getResponseBody` for one of them — and every wait is
//! cut into short sleeps that a signal can end, so a stop costs no more than a
//! poll interval.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::{connect_async, tungstenite::Message};

/// How long one CDP command may take before the walk calls it lost.
const CALL_TIMEOUT: Duration = Duration::from_secs(30);

/// How many page events are kept. A product page fires a few hundred, and the
/// capture looks at them after the load, so the queue must outlive one page.
const EVENT_CAP: usize = 4000;

/// How often a waiting call checks the clock and the stop flag.
const POLL: Duration = Duration::from_millis(200);

/// Chrome's DevTools HTTP endpoints answer on these hosts only.
pub const LOOPBACK_HOSTS: [&str; 3] = ["127.0.0.1", "localhost", "::1"];

/// An event the session queue is asked to hand over.
pub type Matcher = Arc<dyn Fn(&Value) -> bool + Send + Sync + 'static>;

/// True for a host the walk is allowed to drive: its own machine.
pub fn is_loopback(host: &str) -> bool {
    LOOPBACK_HOSTS.contains(
        &host
            .trim_matches(&['[', ']'][..])
            .to_ascii_lowercase()
            .as_str(),
    )
}

/// The host of any URL, lower-cased and without IPv6 brackets.
fn host_of(url: &str) -> Option<String> {
    let parsed = reqwest::Url::parse(url).ok()?;
    Some(
        parsed
            .host_str()?
            .trim_matches(&['[', ']'][..])
            .to_ascii_lowercase(),
    )
}

/// A `--cdp` value is accepted only when it is an http endpoint on this machine.
pub fn cdp_endpoint(value: &str) -> anyhow::Result<reqwest::Url> {
    let parsed = reqwest::Url::parse(value)
        .map_err(|error| anyhow::anyhow!("{value} is not a URL: {error}"))?;
    if parsed.scheme() != "http" {
        return Err(anyhow::anyhow!(
            "refusing a {value} endpoint: it is not plain http on loopback"
        ));
    }
    let host = parsed.host_str().unwrap_or("");
    if !is_loopback(host) {
        return Err(anyhow::anyhow!(
            "refusing cdp host {host}: only {} answer",
            LOOPBACK_HOSTS.join(", ")
        ));
    }
    Ok(parsed)
}

/// The websocket of a tab is connected to only when its host is loopback.
pub fn ensure_loopback(url: &str) -> anyhow::Result<()> {
    if url.starts_with("wss://") {
        return Err(anyhow::anyhow!(
            "refusing websocket {url}: a remote debugger"
        ));
    }
    if !url.starts_with("ws://") {
        return Err(anyhow::anyhow!("refusing websocket {url}: not ws://"));
    }
    let host = host_of(url).unwrap_or_default();
    if !is_loopback(&host) {
        return Err(anyhow::anyhow!("refusing websocket host {host}"));
    }
    Ok(())
}

/// The one HTTP client the walk uses: no redirects, so a debug endpoint cannot
/// send it somewhere else. `--yield-url` is checked with it too.
pub fn http_client() -> anyhow::Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}

/// Item 7: is a Chrome answering on this endpoint? Five seconds, no launch.
pub async fn version_ok(base: &str) -> bool {
    let Ok(client) = http_client() else {
        return false;
    };
    match client
        .get(format!("{base}/json/version"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
    {
        Ok(response) => response.status().is_success(),
        Err(_) => false,
    }
}

/// The tab the walk owns: its id, to close it, and its websocket, to drive it.
pub struct Tab {
    pub id: String,
    pub websocket: String,
}

/// Item 7: the walk opens its own tab and never adopts one someone left open.
pub async fn open_tab(base: &str) -> anyhow::Result<Tab> {
    let client = http_client()?;
    let response = client
        .put(format!("{base}/json/new?about:blank"))
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(|error| anyhow::anyhow!("opening a tab at {base}: {error}"))?;
    if !response.status().is_success() {
        return Err(anyhow::anyhow!(
            "opening a tab at {base}: http {}",
            response.status()
        ));
    }
    let body: Value = response
        .json()
        .await
        .map_err(|error| anyhow::anyhow!("the new tab answered no json: {error}"))?;
    let id = body["id"].as_str().unwrap_or("").to_string();
    let websocket = body["webSocketDebuggerUrl"]
        .as_str()
        .unwrap_or("")
        .to_string();
    if id.is_empty() || websocket.is_empty() {
        return Err(anyhow::anyhow!(
            "the new tab answered without an id or a websocket"
        ));
    }
    Ok(Tab { id, websocket })
}

pub async fn close_tab(base: &str, id: &str) {
    let Ok(client) = http_client() else { return };
    let _ = client
        .get(format!("{base}/json/close/{id}"))
        .timeout(Duration::from_secs(5))
        .send()
        .await;
}

enum Command {
    Call {
        method: String,
        params: Value,
        reply: oneshot::Sender<Result<Value, String>>,
    },
    WaitLoad {
        reply: oneshot::Sender<Result<(), String>>,
    },
    TakeEvents {
        matcher: Matcher,
        reply: oneshot::Sender<Vec<Value>>,
    },
    ClearEvents,
}

pub struct Cdp {
    tx: mpsc::UnboundedSender<Command>,
    alive: Arc<AtomicBool>,
}

impl Cdp {
    /// Attach to the tab and turn on the three domains the walk reads.
    pub async fn connect(websocket: &str) -> anyhow::Result<Cdp> {
        ensure_loopback(websocket)?;
        let (stream, _) = connect_async(websocket).await?;
        let (tx, rx) = mpsc::unbounded_channel();
        let alive = Arc::new(AtomicBool::new(true));
        let flag = Arc::clone(&alive);
        tokio::spawn(async move {
            session(stream, rx).await;
            flag.store(false, Ordering::Relaxed);
        });
        let cdp = Cdp { tx, alive };
        cdp.call("Page.enable", json!({})).await?;
        cdp.call("Page.setLifecycleEventsEnabled", json!({"enabled": true}))
            .await?;
        cdp.call("Runtime.enable", json!({})).await?;
        cdp.call("Network.enable", json!({})).await?;
        Ok(cdp)
    }

    pub fn alive(&self) -> bool {
        self.alive.load(Ordering::Relaxed) && !self.tx.is_closed()
    }

    pub async fn call(&self, method: &str, params: Value) -> anyhow::Result<Value> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(Command::Call {
                method: method.to_string(),
                params,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("browser connection closed"))?;
        let response = tokio::time::timeout(CALL_TIMEOUT, reply_rx)
            .await
            .map_err(|_| anyhow::anyhow!("{method} timed out"))?
            .map_err(|_| anyhow::anyhow!("browser connection closed"))?
            .map_err(|error| anyhow::anyhow!("{method}: {error}"))?;
        if let Some(error) = response.get("error") {
            let message = error["message"].as_str().unwrap_or("cdp error");
            return Err(anyhow::anyhow!("{method}: {message}"));
        }
        Ok(response)
    }

    pub async fn clear_events(&self) -> anyhow::Result<()> {
        self.tx
            .send(Command::ClearEvents)
            .map_err(|_| anyhow::anyhow!("browser connection closed"))
    }

    pub async fn evaluate(&self, expression: &str) -> anyhow::Result<Value> {
        let response = self
            .call(
                "Runtime.evaluate",
                json!({"expression": expression, "returnByValue": true, "awaitPromise": true}),
            )
            .await?;
        if response["result"]["exceptionDetails"].is_object() {
            let text = response["result"]["exceptionDetails"]["text"]
                .as_str()
                .unwrap_or("evaluate failed");
            // `anyhow!(text)` would store the `&str` in the error, which asks
            // `response` to be `'static`; the interpolated form formats eagerly.
            return Err(anyhow::anyhow!("{text}"));
        }
        Ok(response["result"]["result"]
            .get("value")
            .cloned()
            .unwrap_or(Value::Null))
    }

    pub async fn navigate(
        &self,
        url: &str,
        load: Duration,
        stop: &AtomicBool,
    ) -> anyhow::Result<()> {
        self.clear_events().await?;
        self.call("Page.navigate", json!({"url": url})).await?;
        self.wait_for_load(load, stop).await
    }

    pub async fn wait_for_load(&self, load: Duration, stop: &AtomicBool) -> anyhow::Result<()> {
        let (reply_tx, mut reply_rx) = oneshot::channel();
        self.tx
            .send(Command::WaitLoad { reply: reply_tx })
            .map_err(|_| anyhow::anyhow!("browser connection closed"))?;
        let deadline = tokio::time::Instant::now() + load;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(anyhow::anyhow!(
                    "stopped while waiting for the page to load"
                ));
            }
            match tokio::time::timeout_at(deadline, &mut reply_rx).await {
                Ok(Ok(result)) => return result.map_err(|error| anyhow::anyhow!(error)),
                Ok(Err(_)) => return Err(anyhow::anyhow!("browser connection closed")),
                Err(_) => {
                    return Err(anyhow::anyhow!(
                        "the page did not load in {} s",
                        load.as_secs()
                    ))
                }
            }
        }
    }

    /// Hand over every queued event the matcher accepts, oldest first, and keep
    /// the rest queued. Polls until the deadline or the stop flag.
    pub async fn take_events(
        &self,
        timeout: Duration,
        stop: &AtomicBool,
        matcher: Matcher,
    ) -> anyhow::Result<Vec<Value>> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if stop.load(Ordering::Relaxed) {
                return Err(anyhow::anyhow!(
                    "stopped while waiting for the page's own requests"
                ));
            }
            let found = self.drain(matcher.clone()).await?;
            if !found.is_empty() {
                return Ok(found);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(Vec::new());
            }
            tokio::time::sleep(POLL).await;
        }
    }

    /// One pass over what the page has already reported, without waiting: the
    /// document's own response is there the moment the load is done.
    pub async fn events_now(&self, matcher: Matcher) -> Vec<Value> {
        self.drain(matcher).await.unwrap_or_default()
    }

    /// One pass over the queue: the events the matcher accepts, removed from it.
    async fn drain(&self, matcher: Matcher) -> anyhow::Result<Vec<Value>> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(Command::TakeEvents {
                matcher,
                reply: reply_tx,
            })
            .map_err(|_| anyhow::anyhow!("browser connection closed"))?;
        match tokio::time::timeout(CALL_TIMEOUT, reply_rx).await {
            Ok(Ok(events)) => Ok(events),
            Ok(Err(_)) | Err(_) => Err(anyhow::anyhow!("browser connection closed")),
        }
    }

    /// `Network.getResponseBody` for a request the page made.
    pub async fn response_body(&self, request_id: &str) -> anyhow::Result<String> {
        let response = self
            .call("Network.getResponseBody", json!({"requestId": request_id}))
            .await?;
        let body = response["result"]["body"].as_str().unwrap_or("");
        if response["result"]["base64Encoded"]
            .as_bool()
            .unwrap_or(false)
        {
            return Err(anyhow::anyhow!("the history response came base64 encoded"));
        }
        Ok(body.to_string())
    }

    /// A real mouse click at a point the page reported, so the button behaves as
    /// it does for the owner and no script has to touch the page.
    pub async fn click_point(&self, x: f64, y: f64) -> anyhow::Result<()> {
        self.dispatch_mouse("mouseMoved", x, y, false).await?;
        self.dispatch_mouse("mousePressed", x, y, true).await?;
        self.dispatch_mouse("mouseReleased", x, y, true).await
    }

    async fn dispatch_mouse(&self, kind: &str, x: f64, y: f64, button: bool) -> anyhow::Result<()> {
        let mut params = json!({"type": kind, "x": x, "y": y});
        if button {
            params["button"] = json!("left");
            params["clickCount"] = json!(1);
        }
        self.call("Input.dispatchMouseEvent", params).await?;
        Ok(())
    }
}

fn is_load(event: &Value) -> bool {
    match event["method"].as_str() {
        Some("Page.loadEventFired") => true,
        Some("Page.lifecycleEvent") => event["params"]["name"] == "load",
        _ => false,
    }
}

async fn session(
    stream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    mut rx: mpsc::UnboundedReceiver<Command>,
) {
    let (mut write, mut read) = stream.split();
    let mut pending: HashMap<u64, oneshot::Sender<Result<Value, String>>> = HashMap::new();
    let mut events: VecDeque<Value> = VecDeque::new();
    let mut load_waiter: Option<oneshot::Sender<Result<(), String>>> = None;
    let mut next = 1u64;
    loop {
        tokio::select! {
            biased;
            command = rx.recv() => {
                let Some(command) = command else { break };
                match command {
                    Command::ClearEvents => events.clear(),
                    Command::WaitLoad { reply } => {
                        if events.iter().any(is_load) {
                            events.retain(|event| !is_load(event));
                            let _ = reply.send(Ok(()));
                        } else if let Some(previous) = load_waiter.replace(reply) {
                            let _ = previous.send(Err("another load waiter took its place".to_string()));
                        }
                    }
                    Command::TakeEvents { matcher, reply } => {
                        let mut taken = Vec::new();
                        let mut kept = VecDeque::new();
                        while let Some(event) = events.pop_front() {
                            if matcher(&event) { taken.push(event); } else { kept.push_back(event); }
                        }
                        events = kept;
                        let _ = reply.send(taken);
                    }
                    Command::Call { method, params, reply } => {
                        let id = next;
                        next += 1;
                        let message = json!({"id": id, "method": method, "params": params}).to_string();
                        pending.insert(id, reply);
                        if write.send(Message::Text(message.into())).await.is_err() {
                            if let Some(reply) = pending.remove(&id) {
                                let _ = reply.send(Err("browser connection closed".to_string()));
                            }
                            break;
                        }
                    }
                }
            }
            incoming = read.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        let value: Value = serde_json::from_str(text.as_ref()).unwrap_or(Value::Null);
                        if let Some(id) = value.get("id").and_then(|item| item.as_u64()) {
                            if let Some(reply) = pending.remove(&id) {
                                let _ = reply.send(Ok(value));
                            }
                        } else if value.get("method").is_some() {
                            if is_load(&value) {
                                if let Some(reply) = load_waiter.take() {
                                    let _ = reply.send(Ok(()));
                                } else {
                                    push_event(&mut events, value);
                                }
                            } else {
                                push_event(&mut events, value);
                            }
                        }
                    }
                    Some(Ok(Message::Ping(payload))) => {
                        if write.send(Message::Pong(payload)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Err(_)) => break,
                    _ => {}
                }
            }
        }
    }
    for (_, reply) in pending {
        let _ = reply.send(Err("browser connection closed".to_string()));
    }
    if let Some(reply) = load_waiter {
        let _ = reply.send(Err("browser connection closed".to_string()));
    }
}

fn push_event(events: &mut VecDeque<Value>, event: Value) {
    if events.len() >= EVENT_CAP {
        events.pop_front();
    }
    events.push_back(event);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn websocket_hosts_other_than_loopback_are_refused() {
        assert!(ensure_loopback("ws://127.0.0.1:9/devtools/page/1").is_ok());
        assert!(ensure_loopback("ws://localhost:9/devtools/page/1").is_ok());
        assert!(ensure_loopback("ws://[::1]:9/devtools/page/1").is_ok());
        let error = ensure_loopback("ws://example.com/devtools/page/1").unwrap_err();
        assert!(error.to_string().contains("refusing websocket host"));
        assert!(ensure_loopback("wss://127.0.0.1:9/devtools/page/1").is_err());
        assert!(ensure_loopback("http://127.0.0.1:9/json").is_err());
    }

    #[test]
    fn cdp_endpoints_other_than_loopback_are_refused() {
        assert!(cdp_endpoint("http://127.0.0.1:9222").is_ok());
        assert!(cdp_endpoint("http://localhost:9222").is_ok());
        assert!(cdp_endpoint("http://[::1]:9222").is_ok());
        assert!(cdp_endpoint("http://127.0.0.1:9222/").is_ok());
        assert!(cdp_endpoint("http://10.0.0.5:9222").is_err());
        assert!(cdp_endpoint("https://127.0.0.1:9222").is_err());
        assert!(cdp_endpoint("not a url").is_err());
        assert!(cdp_endpoint("http://93.184.216.34:9222").is_err());
    }

    #[test]
    fn loopback_hosts_are_named_once_and_case_does_not_matter() {
        assert!(is_loopback("[::1]"));
        assert!(is_loopback("LocalHost"));
        assert!(!is_loopback("127.0.0.2"));
        assert!(!is_loopback("localhost.example.com"));
        assert!(!is_loopback(""));
    }
}
