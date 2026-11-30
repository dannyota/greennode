use std::{
    pin::Pin,
    sync::{Arc, Mutex},
    task::Poll,
};

use bytes::Bytes;
use hyper::body::{Body, Frame, Incoming};

use crate::{Clock, RequestContext};

pub(super) struct Parked {
    body: Arc<Mutex<Option<Incoming>>>,
    watcher: tokio::task::JoinHandle<()>,
}

impl Parked {
    pub(super) fn new(body: Incoming, context: RequestContext, clock: Arc<dyn Clock>) -> Self {
        let body = Arc::new(Mutex::new(Some(body)));
        let watched = body.clone();
        let watcher = tokio::spawn(async move {
            context.wait(clock.as_ref()).await;
            watched
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
        });
        Self { body, watcher }
    }

    pub(super) async fn frame(&mut self) -> Option<Result<Frame<Bytes>, hyper::Error>> {
        std::future::poll_fn(|cx| {
            let mut body = self
                .body
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match body.as_mut() {
                Some(body) => Pin::new(body).poll_frame(cx),
                None => Poll::Ready(None),
            }
        })
        .await
    }
}

impl Drop for Parked {
    fn drop(&mut self) {
        self.body
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        self.watcher.abort();
    }
}
