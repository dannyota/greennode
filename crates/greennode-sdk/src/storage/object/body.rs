use bytes::Bytes;

use crate::{
    ContextEnd, Error,
    wire::s3::{ReadFailure, Reply},
};

use super::error::object_error;

/// Owned download body with the original request deadline and byte bounds.
pub struct ObjectBody {
    reply: Reply,
    length: i64,
    limit: i64,
    read: i64,
    terminal: Option<Option<(&'static str, Option<ContextEnd>)>>,
    closed: bool,
}

crate::error::debug_record!(ObjectBody => |self, f| {
    if self.reply.reflects("ObjectBody") { Ok(()) } else { f.write_str("ObjectBody") }
});

impl crate::wire::product::output::PublicOutput for ObjectBody {
    fn public_reflects(&self, _: &crate::wire::product::output::FieldScan<'_>, _: bool) -> bool {
        false
    }
}

#[expect(
    clippy::result_large_err,
    reason = "Errors retain typed SDK diagnostics"
)]
impl ObjectBody {
    pub(super) fn new(mut reply: Reply, length: i64, limit: i64) -> Self {
        reply.park();
        Self {
            reply,
            length,
            limit,
            read: 0,
            terminal: None,
            closed: false,
        }
    }

    /// Reads the next nonempty chunk. Clean EOF is reported as `Ok(None)`.
    pub async fn next_chunk(&mut self) -> Result<Option<Bytes>, Error> {
        self.next_screened_chunk().await
    }

    async fn next_screened_chunk(&mut self) -> Result<Option<Bytes>, Error> {
        let error = |reply, code, end| object_error("storage.GetObject", Some(reply), code, end);
        if self.closed {
            return Err(error(&self.reply, "ObjectBodyClosed", None));
        }
        if let Some(terminal) = self.terminal {
            return terminal.map_or(Ok(None), |(code, end)| Err(error(&self.reply, code, end)));
        }
        let remaining = self.limit.min(if self.length < 0 {
            self.limit
        } else {
            self.length
        }) - self.read;
        let terminal = match self.reply.chunk().await {
            Ok(Some(bytes)) if bytes.len() as i64 <= remaining => {
                self.read += bytes.len() as i64;
                return Ok(Some(bytes));
            }
            Ok(Some(bytes)) if remaining > 0 => {
                self.reply.close();
                self.terminal = Some(Some(("ObjectTooLarge", None)));
                return Ok(Some(bytes.slice(..remaining as usize)));
            }
            Ok(Some(_)) => Some(("ObjectTooLarge", None)),
            Ok(None) | Err(ReadFailure::Network) if self.length >= 0 && self.read < self.length => {
                Some(("IncompleteObject", None))
            }
            Ok(None) => None,
            Err(ReadFailure::Context(end)) => Some(("RequestFailed", Some(end))),
            Err(_) => Some(("RequestFailed", None)),
        };
        self.reply.close();
        self.terminal = Some(terminal);
        terminal.map_or(Ok(None), |(code, end)| Err(error(&self.reply, code, end)))
    }

    /// Closes the stream without reading or draining it.
    pub fn close(&mut self) {
        self.closed = true;
        self.reply.close();
    }
}
