use core::future::poll_fn;
use core::net::{Ipv4Addr, SocketAddrV4};
use core::task::Poll;

use embassy_time::with_timeout;
use opendeskphone_platform::NetError;
use smoltcp::iface::SocketHandle;
use smoltcp::socket::{tcp, udp};
use smoltcp::wire::IpAddress;

use crate::{CONNECT_TIMEOUT, Core, endpoint};

const UDP_BUFFER: usize = 8192;
const UDP_SLOTS: usize = 16;
const TCP_RX_BUFFER: usize = 16384;
const TCP_TX_BUFFER: usize = 8192;

/// A bound UDP socket; dropping it unbinds the port.
pub struct UdpSocket {
    core: &'static Core,
    handle: SocketHandle,
    port: u16,
}

impl UdpSocket {
    /// Port 0 picks an ephemeral port.  A port already bound gives
    /// `NetError::Refused`.
    pub(crate) fn bind(core: &'static Core, port: u16) -> Result<Self, NetError> {
        let port = if port == 0 {
            core.ephemeral_port()
        } else {
            port
        };
        let handle = core
            .inner
            .borrow_mut()
            .add_udp(port, UDP_BUFFER, UDP_BUFFER, UDP_SLOTS)?;
        Ok(UdpSocket { core, handle, port })
    }

    fn with<R>(&self, f: impl FnOnce(&mut udp::Socket<'static>) -> R) -> R {
        f(self.core.inner.borrow_mut().sockets.get_mut(self.handle))
    }
}

impl opendeskphone_platform::UdpSocket for UdpSocket {
    async fn send_to(&self, data: &[u8], to: SocketAddrV4) -> Result<(), NetError> {
        let to = endpoint(to);
        let r = poll_fn(|cx| {
            self.with(|s| {
                if data.len() > s.payload_send_capacity() {
                    return Poll::Ready(Err(NetError::NoMemory));
                }
                match s.send_slice(data, to) {
                    Ok(()) => Poll::Ready(Ok(())),
                    Err(udp::SendError::BufferFull) => {
                        s.register_send_waker(cx.waker());
                        Poll::Pending
                    }
                    Err(udp::SendError::Unaddressable) => Poll::Ready(Err(NetError::NoRoute)),
                }
            })
        })
        .await;
        self.core.wake_poll();
        r
    }

    /// A datagram longer than `buf` is dropped with `NetError::NoMemory`.
    async fn recv_from(&self, buf: &mut [u8]) -> Result<(usize, SocketAddrV4), NetError> {
        poll_fn(|cx| {
            self.with(|s| match s.recv_slice(buf) {
                Ok((n, meta)) => match meta.endpoint.addr {
                    IpAddress::Ipv4(a) => {
                        Poll::Ready(Ok((n, SocketAddrV4::new(a, meta.endpoint.port))))
                    }
                    #[allow(unreachable_patterns)]
                    _ => Poll::Ready(Err(NetError::NotFound)),
                },
                Err(udp::RecvError::Exhausted) => {
                    s.register_recv_waker(cx.waker());
                    Poll::Pending
                }
                Err(udp::RecvError::Truncated) => Poll::Ready(Err(NetError::NoMemory)),
            })
        })
        .await
    }

    fn local_addr(&self) -> SocketAddrV4 {
        SocketAddrV4::new(
            self.core.local_ipv4().unwrap_or(Ipv4Addr::UNSPECIFIED),
            self.port,
        )
    }
}

impl Drop for UdpSocket {
    fn drop(&mut self) {
        self.core.inner.borrow_mut().sockets.remove(self.handle);
    }
}

/// A TCP connection; dropping it closes the connection in the background.
pub struct TcpSocket {
    core: &'static Core,
    handle: SocketHandle,
}

impl TcpSocket {
    pub(crate) async fn connect(core: &'static Core, to: SocketAddrV4) -> Result<Self, NetError> {
        if core.local_ipv4().is_none() {
            return Err(NetError::NoRoute);
        }
        let port = core.ephemeral_port();
        let socket = {
            let mut inner = core.inner.borrow_mut();
            let handle = inner.add_tcp(TCP_RX_BUFFER, TCP_TX_BUFFER);
            let socket = TcpSocket { core, handle };
            let inner = &mut *inner;
            inner
                .sockets
                .get_mut::<tcp::Socket>(handle)
                .connect(inner.iface.context(), endpoint(to), port)
                .map_err(|_| NetError::NoRoute)?;
            socket
        };
        core.wake_poll();
        let established = poll_fn(|cx| {
            socket.with(|s| match s.state() {
                tcp::State::Closed => Poll::Ready(Err(NetError::Refused)),
                tcp::State::SynSent | tcp::State::SynReceived => {
                    s.register_send_waker(cx.waker());
                    s.register_recv_waker(cx.waker());
                    Poll::Pending
                }
                _ => Poll::Ready(Ok(())),
            })
        });
        match with_timeout(CONNECT_TIMEOUT, established).await {
            Ok(Ok(())) => Ok(socket),
            Ok(Err(e)) => Err(e),
            Err(_) => Err(NetError::Timeout),
        }
    }

    pub(crate) async fn accept(core: &'static Core, port: u16) -> Result<Self, NetError> {
        let socket = {
            let mut inner = core.inner.borrow_mut();
            let handle = inner.add_tcp(TCP_RX_BUFFER, TCP_TX_BUFFER);
            let socket = TcpSocket { core, handle };
            inner
                .sockets
                .get_mut::<tcp::Socket>(handle)
                .listen(port)
                .map_err(|_| NetError::Refused)?;
            socket
        };
        core.wake_poll();
        poll_fn(|cx| {
            socket.with(|s| match s.state() {
                tcp::State::Listen | tcp::State::SynReceived => {
                    s.register_send_waker(cx.waker());
                    s.register_recv_waker(cx.waker());
                    Poll::Pending
                }
                // A connection reset during the handshake leaves the
                // socket closed instead of listening again.
                tcp::State::Closed => {
                    let _ = s.listen(port);
                    s.register_recv_waker(cx.waker());
                    Poll::Pending
                }
                _ => Poll::Ready(()),
            })
        })
        .await;
        Ok(socket)
    }

    fn with<R>(&self, f: impl FnOnce(&mut tcp::Socket<'static>) -> R) -> R {
        f(self.core.inner.borrow_mut().sockets.get_mut(self.handle))
    }

    /// The peer's address.
    pub fn remote_addr(&self) -> Option<SocketAddrV4> {
        self.with(|s| match s.remote_endpoint()?.addr {
            IpAddress::Ipv4(a) => Some(SocketAddrV4::new(a, s.remote_endpoint()?.port)),
            #[allow(unreachable_patterns)]
            _ => None,
        })
    }
}

impl opendeskphone_platform::TcpStream for TcpSocket {
    /// Returns 0 at the end of the stream.
    async fn read(&mut self, buf: &mut [u8]) -> Result<usize, NetError> {
        if buf.is_empty() {
            return Ok(0);
        }
        let r = poll_fn(|cx| {
            self.with(|s| match s.recv_slice(buf) {
                Ok(0) => {
                    s.register_recv_waker(cx.waker());
                    Poll::Pending
                }
                Ok(n) => Poll::Ready(Ok(n)),
                Err(tcp::RecvError::Finished) => Poll::Ready(Ok(0)),
                Err(tcp::RecvError::InvalidState) => Poll::Ready(Err(NetError::Reset)),
            })
        })
        .await;
        // Lets the window update go out.
        self.core.wake_poll();
        r
    }

    async fn write_all(&mut self, mut data: &[u8]) -> Result<(), NetError> {
        while !data.is_empty() {
            let n = poll_fn(|cx| {
                self.with(|s| match s.send_slice(data) {
                    Ok(0) => {
                        s.register_send_waker(cx.waker());
                        Poll::Pending
                    }
                    Ok(n) => Poll::Ready(Ok(n)),
                    Err(tcp::SendError::InvalidState) => Poll::Ready(Err(NetError::Reset)),
                })
            })
            .await?;
            data = &data[n..];
            self.core.wake_poll();
        }
        Ok(())
    }

    /// Sends FIN after the queued data and waits, at most a few seconds,
    /// for the peer to acknowledge it.
    async fn close(&mut self) {
        self.with(|s| s.close());
        self.core.wake_poll();
        let closed = poll_fn(|cx| {
            self.with(|s| match s.state() {
                tcp::State::Closed | tcp::State::TimeWait | tcp::State::FinWait2 => Poll::Ready(()),
                _ => {
                    s.register_send_waker(cx.waker());
                    s.register_recv_waker(cx.waker());
                    Poll::Pending
                }
            })
        });
        let _ = with_timeout(embassy_time::Duration::from_secs(5), closed).await;
    }

    fn remote_addr(&self) -> Option<SocketAddrV4> {
        let ep = self.with(|s| s.remote_endpoint())?;
        match ep.addr {
            IpAddress::Ipv4(a) => Some(SocketAddrV4::new(a, ep.port)),
            #[allow(unreachable_patterns)]
            _ => None,
        }
    }
}

impl Drop for TcpSocket {
    fn drop(&mut self) {
        self.core.inner.borrow_mut().close_tcp(self.handle);
        self.core.wake_poll();
    }
}
