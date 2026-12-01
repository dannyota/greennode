use std::{
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
};

use bytes::Bytes;
use hyper::body::{Body, Frame, SizeHint};
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::RequestContext;

use super::{Payload, Reply, Request, RequestBody, SendFailure, Sender};

impl Sender {
    #[expect(
        clippy::result_large_err,
        reason = "Retains typed S3 diagnostics and dispatch"
    )]
    pub(crate) async fn upload(
        &self,
        ctx: &RequestContext,
        mut request: Request<'_>,
        source: &mut (impl AsyncRead + Send + Unpin + ?Sized),
        length: u64,
        hash: [u8; 32],
    ) -> Result<(Reply, bool), SendFailure> {
        if length == 0 {
            return self.send(ctx, request).await.map(|reply| (reply, true));
        }
        let delivered = Arc::new(AtomicU64::new(0));
        let (send, receive) = tokio::sync::mpsc::channel(1);
        let body = UploadBody {
            receive,
            remaining: length,
            delivered: delivered.clone(),
        };
        request.payload = Payload::Streamed {
            body: RequestBody::Upload(body),
            sha256: hash,
        };
        let send_request = self.send(ctx, request);
        let upload = self.within(ctx, fill(source, length, send));
        tokio::pin!(send_request, upload);
        let reply = tokio::select! {
            biased;
            reply = &mut send_request => reply,
            _ = &mut upload => send_request.await,
        }?;
        Ok((reply, delivered.load(Ordering::Acquire) == length))
    }
}

type UploadFrame = Result<Frame<Bytes>, std::io::Error>;

pub(crate) struct UploadBody {
    receive: tokio::sync::mpsc::Receiver<UploadFrame>,
    remaining: u64,
    delivered: Arc<AtomicU64>,
}

impl Body for UploadBody {
    type Data = Bytes;
    type Error = std::io::Error;

    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<UploadFrame>> {
        let frame = std::task::ready!(self.receive.poll_recv(cx));
        if let Some(Ok(frame)) = &frame {
            let count = frame.data_ref().map_or(0, |data| data.len() as u64);
            self.remaining -= count;
            self.delivered.fetch_add(count, Ordering::Release);
        }
        Poll::Ready(frame)
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.remaining)
    }
}

async fn fill(
    body: &mut (impl AsyncRead + Unpin + ?Sized),
    mut remaining: u64,
    send: tokio::sync::mpsc::Sender<UploadFrame>,
) {
    while remaining != 0 {
        let mut buffer = vec![0; remaining.min(32 * 1024) as usize];
        let read = body.read(&mut buffer).await;
        let frame = match read {
            Ok(count) if count > 0 => {
                remaining -= count as u64;
                buffer.truncate(count);
                Ok(Frame::data(Bytes::from(buffer)))
            }
            _ => Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof)),
        };
        let done = frame.is_err();
        if send.send(frame).await.is_err() || done {
            return;
        }
    }
}
