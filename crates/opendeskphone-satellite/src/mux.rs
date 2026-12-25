//! The streams of one tunnel, over yamux.

use std::future::poll_fn;
use std::task::Poll;

use tokio::sync::{mpsc, oneshot};
use tokio_util::compat::{Compat, FuturesAsyncReadCompatExt, TokioAsyncReadCompatExt};
use yamux::{Config, Connection, Mode};

use crate::Io;

pub type Stream = Compat<yamux::Stream>;

/// Streams a side may have open at once.
const STREAMS: usize = 64;

/// Opens streams while the task that runs the connection lives.
#[derive(Clone)]
pub struct Opener(mpsc::Sender<oneshot::Sender<Stream>>);

impl Opener {
    pub async fn open(&self) -> Result<Stream, String> {
        let gone = |_| "the tunnel is down".to_owned();
        let (tx, rx) = oneshot::channel();
        self.0.send(tx).await.map_err(|_| gone(()))?;
        rx.await.map_err(|_| gone(()))
    }
}

/// Takes `io` for a connection.  The future runs the connection until it
/// ends; streams that the other side opens arrive at the receiver.
pub fn start(
    io: impl Io + 'static,
    mode: Mode,
) -> (
    Opener,
    mpsc::Receiver<Stream>,
    impl Future<Output = String> + Send,
) {
    let mut config = Config::default();
    config.set_max_num_streams(STREAMS);
    config.set_max_connection_receive_window(Some(STREAMS * yamux::DEFAULT_CREDIT as usize));
    // Audio waits behind at most this much of a download.
    config.set_split_send_size(2 * 1024);
    let mut connection = Connection::new(io.compat(), config, mode);
    let (open_tx, mut open) = mpsc::channel::<oneshot::Sender<Stream>>(8);
    let (accept, accepted) = mpsc::channel(8);
    let run = async move {
        let mut wanted: Option<oneshot::Sender<Stream>> = None;
        poll_fn(move |cx| {
            loop {
                if wanted.is_none()
                    && let Poll::Ready(Some(w)) = open.poll_recv(cx)
                {
                    wanted = Some(w);
                }
                if wanted.is_some()
                    && let Poll::Ready(opened) = connection.poll_new_outbound(cx)
                {
                    match opened {
                        Ok(s) => {
                            let _ = wanted.take().expect("just seen").send(s.compat());
                        }
                        Err(e) => return Poll::Ready(e.to_string()),
                    }
                    continue;
                }
                return match connection.poll_next_inbound(cx) {
                    Poll::Ready(Some(Ok(s))) => {
                        // A side that takes no streams, or not fast enough,
                        // has them closed.
                        let _ = accept.try_send(s.compat());
                        continue;
                    }
                    Poll::Ready(Some(Err(e))) => Poll::Ready(e.to_string()),
                    Poll::Ready(None) => Poll::Ready("closed".to_owned()),
                    Poll::Pending => Poll::Pending,
                };
            }
        })
        .await
    };
    (Opener(open_tx), accepted, run)
}
