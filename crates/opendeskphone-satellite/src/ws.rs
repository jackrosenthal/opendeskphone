//! The WebSocket that carries a tunnel's bytes, in binary messages.  The
//! messages' boundaries mean nothing: a proxy may move them.

use std::future::ready;
use std::io;

use bytes::Bytes;
use futures::{SinkExt, StreamExt};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{Message, protocol::WebSocketConfig};
use tokio_util::io::{CopyToBytes, SinkWriter, StreamReader};

use crate::{BoxIo, Io};

/// The longest message taken from the other side, whose TLS records of at
/// most 16 KiB travel in a message each.
const MAX_MESSAGE: usize = 256 * 1024;

fn config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(Some(MAX_MESSAGE))
        .max_frame_size(Some(MAX_MESSAGE))
        // Audio does not wait for more to send.
        .write_buffer_size(0)
}

/// Asks for the tunnel.  The outer error is the connection's; the inner one
/// is the HTTP status of a refusal.
#[cfg(feature = "client")]
pub(crate) async fn request(
    io: impl Io + 'static,
    url: &crate::Url,
) -> io::Result<Result<BoxIo, u16>> {
    let url = url.to_string().replacen("https", "wss", 1);
    match tokio_tungstenite::client_async_with_config(url, io, Some(config())).await {
        Ok((ws, _)) => Ok(Ok(bytes(ws))),
        Err(tokio_tungstenite::tungstenite::Error::Http(answer)) => {
            Ok(Err(answer.status().as_u16()))
        }
        Err(e) => Err(io::Error::other(e)),
    }
}

/// Answers a request for a tunnel; the path is the proxy's concern.
#[cfg(feature = "server")]
pub(crate) async fn accept(io: impl Io + 'static) -> io::Result<BoxIo> {
    tokio_tungstenite::accept_async_with_config(io, Some(config()))
        .await
        .map(bytes)
        .map_err(io::Error::other)
}

fn bytes(ws: WebSocketStream<impl Io + 'static>) -> BoxIo {
    let (sink, stream) = ws.split();
    let read = stream.filter_map(|message| {
        ready(match message {
            Ok(Message::Binary(b)) => Some(Ok(b)),
            Ok(_) => None,
            Err(e) => Some(Err(io::Error::other(e))),
        })
    });
    let write = sink
        .sink_map_err(io::Error::other)
        .with(|b: Bytes| ready(Ok::<_, io::Error>(Message::Binary(b))));
    Box::new(tokio::io::join(
        StreamReader::new(read),
        SinkWriter::new(CopyToBytes::new(write)),
    ))
}
