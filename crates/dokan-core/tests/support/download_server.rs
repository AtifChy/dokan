use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use axum::{
    Router,
    body::{Body, Bytes},
    extract::{Request, State},
    http::{HeaderMap, Response, StatusCode},
};
use futures_util::stream;
use tokio::{
    net::TcpListener,
    sync::{Notify, Semaphore},
    task::JoinHandle,
};

pub struct ServerState {
    pub records: Mutex<Vec<(String, HeaderMap)>>,
    pub redirects: Mutex<HashMap<String, String>>,
    pub started: AtomicUsize,
    active: AtomicUsize,
    pub peak: AtomicUsize,
    notify: Notify,
    gate: Semaphore,
}

impl Default for ServerState {
    fn default() -> Self {
        Self {
            records: Mutex::new(Vec::new()),
            redirects: Mutex::new(HashMap::new()),
            started: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
            notify: Notify::new(),
            gate: Semaphore::new(0),
        }
    }
}

pub struct Server {
    pub base: String,
    pub state: Arc<ServerState>,
    task: JoinHandle<()>,
}

impl Server {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(ServerState {
            gate: Semaphore::new(0),
            ..Default::default()
        });
        let app = Router::new().fallback(reply).with_state(Arc::clone(&state));
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self {
            base: format!("http://{address}"),
            state,
            task,
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }
    pub fn other_host_url(&self, path: &str) -> String {
        self.url(path).replace("127.0.0.1", "localhost")
    }
    pub fn redirect(&self, path: &str, location: &str) {
        self.state
            .redirects
            .lock()
            .unwrap()
            .insert(path.to_owned(), location.to_owned());
    }
    pub fn release(&self) {
        self.state.gate.add_permits(10_000);
    }

    pub async fn wait_started(&self, count: usize) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.state.started.load(Ordering::SeqCst) < count {
                self.state.notify.notified().await;
            }
        })
        .await
        .expect("loopback requests did not arrive");
    }

    pub fn headers_for(&self, path: &str) -> HeaderMap {
        self.state
            .records
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| p == path)
            .unwrap()
            .1
            .clone()
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Active(Arc<ServerState>);
impl Drop for Active {
    fn drop(&mut self) {
        self.0.active.fetch_sub(1, Ordering::SeqCst);
    }
}

async fn reply(State(state): State<Arc<ServerState>>, request: Request) -> Response<Body> {
    let path = request.uri().path().to_owned();
    let active = state.active.fetch_add(1, Ordering::SeqCst) + 1;
    state.peak.fetch_max(active, Ordering::SeqCst);
    let guard = Active(Arc::clone(&state));
    state
        .records
        .lock()
        .unwrap()
        .push((path.clone(), request.headers().clone()));
    state.started.fetch_add(1, Ordering::SeqCst);
    state.notify.notify_one();
    if path.starts_with("/slow-hop") {
        tokio::time::sleep(Duration::from_millis(40)).await;
    }
    let location = state.redirects.lock().unwrap().get(&path).cloned();
    if let Some(location) = location {
        return Response::builder()
            .status(StatusCode::FOUND)
            .header("location", location)
            .body(Body::empty())
            .unwrap();
    }
    if path.starts_with("/hold") {
        state.gate.acquire().await.unwrap().forget();
    }
    if path.starts_with("/body-hold") {
        return Response::builder()
            .header("content-length", "3")
            .body(Body::from_stream(stream::once(async move {
                let _guard = guard;
                state.gate.acquire().await.unwrap().forget();
                Ok::<_, std::io::Error>(Bytes::from_static(b"abc"))
            })))
            .unwrap();
    }
    let mut builder = Response::builder();
    let body = match path.as_str() {
        "/status" => {
            builder = builder.status(503);
            Body::from("unavailable")
        }
        "/bad" => Body::from("abd"),
        "/empty" => Body::empty(),
        "/partial" => {
            builder = builder.status(206).header("content-range", "bytes 0-2/3");
            Body::from("abc")
        }
        "/range-on-200" => {
            builder = builder.header("content-range", "bytes 0-2/3");
            Body::from("abc")
        }
        "/encoded" => {
            builder = builder.header("content-encoding", "gzip");
            Body::from("abc")
        }
        "/chunked" => Body::from_stream(stream::iter([
            Ok::<_, std::io::Error>(Bytes::from_static(b"a")),
            Ok(Bytes::from_static(b"bc")),
        ])),
        "/truncated" => {
            builder = builder.header("content-length", "3");
            Body::from_stream(stream::iter([
                Ok(Bytes::from_static(b"ab")),
                Err(std::io::Error::other("fixture truncation")),
            ]))
        }
        _ => Body::from("abc"),
    };
    drop(guard);
    builder.body(body).unwrap()
}
