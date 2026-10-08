//! A minimal local HTTP server used only by tests: records every request
//! that actually reaches it, so tests can assert precisely when the real
//! backend was (and wasn't) touched.

use std::convert::Infallible;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use hyper::service::{make_service_fn, service_fn};
use hyper::{Body, Request, Response, Server};
use tokio::sync::oneshot;

pub struct TestServer {
    pub addr: SocketAddr,
    pub hits: Arc<Mutex<Vec<(String, String)>>>,
    pub content_types: Arc<Mutex<Vec<Option<String>>>>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl TestServer {
    pub async fn start() -> Self {
        let hits: Arc<Mutex<Vec<(String, String)>>> = Arc::new(Mutex::new(Vec::new()));
        let hits_for_service = hits.clone();
        let content_types: Arc<Mutex<Vec<Option<String>>>> = Arc::new(Mutex::new(Vec::new()));
        let content_types_for_service = content_types.clone();

        let make_svc = make_service_fn(move |_conn| {
            let hits = hits_for_service.clone();
            let content_types = content_types_for_service.clone();
            async move {
                Ok::<_, Infallible>(service_fn(move |req: Request<Body>| {
                    let hits = hits.clone();
                    let content_types = content_types.clone();
                    async move {
                        hits.lock()
                            .unwrap()
                            .push((req.method().to_string(), req.uri().path().to_string()));
                        content_types.lock().unwrap().push(
                            req.headers()
                                .get(hyper::header::CONTENT_TYPE)
                                .and_then(|v| v.to_str().ok())
                                .map(|s| s.to_string()),
                        );
                        Ok::<_, Infallible>(Response::new(Body::from(r#"{"ok":true}"#)))
                    }
                }))
            }
        });

        let addr: SocketAddr = ([127, 0, 0, 1], 0).into();
        let server = Server::bind(&addr).serve(make_svc);
        let actual_addr = server.local_addr();

        let (tx, rx) = oneshot::channel::<()>();
        let graceful = server.with_graceful_shutdown(async {
            rx.await.ok();
        });
        tokio::spawn(graceful);

        Self {
            addr: actual_addr,
            hits,
            content_types,
            shutdown: Some(tx),
        }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }

    pub fn hits(&self) -> Vec<(String, String)> {
        self.hits.lock().unwrap().clone()
    }

    /// The `Content-Type` header (if any) of every request received, in order.
    pub fn content_types(&self) -> Vec<Option<String>> {
        self.content_types.lock().unwrap().clone()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
    }
}
