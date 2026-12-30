use std::net::SocketAddr;

use axum::Router;
use tokio::{net::TcpListener, task::JoinHandle};

/// Owned loopback HTTP listener aborted automatically on drop.
pub struct LoopbackServer {
    pub address: SocketAddr,
    task: JoinHandle<()>,
}

impl LoopbackServer {
    /// Bind an ephemeral localhost listener and serve the supplied router.
    pub async fn start(router: Router) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { address, task }
    }

    /// Format an HTTP URL pointing at the given request path.
    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    /// Stop serving immediately so subsequent requests verify offline behavior.
    pub fn stop(self) {
        self.task.abort();
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}
