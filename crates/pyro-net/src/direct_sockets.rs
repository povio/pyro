//! Direct Sockets (`TCPSocket`, `UDPSocket`, `TCPServerSocket`) async I/O backend.
//!
//! Runs on a dedicated single-threaded Tokio runtime (`pyro-direct-sockets`) so
//! page threads never block on socket connect, bind, read, write, or accept.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, OnceLock};

use socket2::{Domain, Protocol, SockAddr, Socket, Type};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{mpsc, oneshot};

pub type SocketSink = Box<dyn Fn(SocketEvent) + Send + Sync>;

#[derive(Debug, Default, Clone)]
pub struct TcpOptions {
    pub no_delay: bool,
    pub send_buffer_size: Option<u32>,
    pub receive_buffer_size: Option<u32>,
}

#[derive(Debug, Default, Clone)]
pub struct TcpServerOptions {
    pub local_port: Option<u16>,
    pub backlog: Option<u32>,
    pub ipv6_only: Option<bool>,
}

#[derive(Debug, Default, Clone)]
pub struct UdpOptions {
    pub remote_address: Option<String>,
    pub remote_port: Option<u16>,
    pub local_address: Option<String>,
    pub local_port: Option<u16>,
    pub ipv6_only: Option<bool>,
    pub send_buffer_size: Option<u32>,
    pub receive_buffer_size: Option<u32>,
    pub multicast_time_to_live: Option<u8>,
    pub multicast_loopback: Option<bool>,
    pub multicast_allow_address_sharing: Option<bool>,
}

pub struct AcceptedTcp {
    stream: TcpStream,
    local_addr: SocketAddr,
    remote_addr: SocketAddr,
}

pub enum SocketEvent {
    TcpOpened {
        local_address: String,
        local_port: u16,
        remote_address: String,
        remote_port: u16,
    },
    TcpServerOpened {
        local_address: String,
        local_port: u16,
    },
    TcpServerAccepted {
        accepted: AcceptedTcp,
        local_address: String,
        local_port: u16,
        remote_address: String,
        remote_port: u16,
    },
    UdpOpened {
        local_address: String,
        local_port: u16,
        remote_address: Option<String>,
        remote_port: Option<u16>,
    },
    OpenFailed {
        error: String,
    },
    Data {
        bytes: Vec<u8>,
        remote_address: Option<String>,
        remote_port: Option<u16>,
    },
    ReadClosed,
    ReadError(String),
    WriteAck(u64),
    WriteError(u64, String),
    MulticastAck(u64, Result<(), String>),
    Closed,
}

enum Cmd {
    Write {
        id: u64,
        bytes: Vec<u8>,
        target: Option<(String, u16)>,
    },
    JoinGroup {
        id: u64,
        addr: String,
    },
    LeaveGroup {
        id: u64,
        addr: String,
    },
    CloseRead,
    Close,
}

#[derive(Clone)]
pub struct SocketHandle {
    tx: mpsc::UnboundedSender<Cmd>,
}

impl SocketHandle {
    pub fn write(&self, id: u64, bytes: Vec<u8>, target: Option<(String, u16)>) {
        let _ = self.tx.send(Cmd::Write { id, bytes, target });
    }

    pub fn join_group(&self, id: u64, addr: String) {
        let _ = self.tx.send(Cmd::JoinGroup { id, addr });
    }

    pub fn leave_group(&self, id: u64, addr: String) {
        let _ = self.tx.send(Cmd::LeaveGroup { id, addr });
    }

    pub fn close_read(&self) {
        let _ = self.tx.send(Cmd::CloseRead);
    }

    pub fn close(&self) {
        let _ = self.tx.send(Cmd::Close);
    }
}

fn runtime() -> &'static tokio::runtime::Handle {
    static HANDLE: OnceLock<tokio::runtime::Handle> = OnceLock::new();
    HANDLE.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::Builder::new()
            .name("pyro-direct-sockets".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("direct-sockets tokio runtime");
                let _ = tx.send(rt.handle().clone());
                rt.block_on(std::future::pending::<()>());
            })
            .expect("spawn direct-sockets thread");
        rx.recv().expect("direct-sockets runtime handle")
    })
}

async fn resolve_one(host: &str, port: u16) -> Result<SocketAddr, String> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        return Ok(SocketAddr::new(ip, port));
    }
    tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| e.to_string())?
        .next()
        .ok_or_else(|| format!("Failed to resolve {host}"))
}

pub fn open_tcp(remote_address: String, remote_port: u16, options: TcpOptions, sink: SocketSink) -> SocketHandle {
    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    let sink = Arc::new(sink);
    runtime().spawn(async move {
        let addr = match resolve_one(&remote_address, remote_port).await {
            Ok(a) => a,
            Err(error) => {
                sink(SocketEvent::OpenFailed { error });
                return;
            }
        };
        let stream = match TcpStream::connect(addr).await {
            Ok(s) => s,
            Err(e) => {
                sink(SocketEvent::OpenFailed { error: e.to_string() });
                return;
            }
        };
        if options.no_delay {
            let _ = stream.set_nodelay(true);
        }
        let Ok(local) = stream.local_addr() else {
            sink(SocketEvent::OpenFailed { error: "Failed to read local address".into() });
            return;
        };
        let Ok(remote) = stream.peer_addr() else {
            sink(SocketEvent::OpenFailed { error: "Failed to read peer address".into() });
            return;
        };
        sink(SocketEvent::TcpOpened {
            local_address: local.ip().to_string(),
            local_port: local.port(),
            remote_address: remote.ip().to_string(),
            remote_port: remote.port(),
        });
        run_tcp_stream(stream, &mut rx, sink).await;
    });
    SocketHandle { tx }
}

pub fn accept_tcp(accepted: AcceptedTcp, sink: SocketSink) -> SocketHandle {
    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    let sink = Arc::new(sink);
    runtime().spawn(async move {
        sink(SocketEvent::TcpOpened {
            local_address: accepted.local_addr.ip().to_string(),
            local_port: accepted.local_addr.port(),
            remote_address: accepted.remote_addr.ip().to_string(),
            remote_port: accepted.remote_addr.port(),
        });
        run_tcp_stream(accepted.stream, &mut rx, sink).await;
    });
    SocketHandle { tx }
}

async fn run_tcp_stream(stream: TcpStream, rx: &mut mpsc::UnboundedReceiver<Cmd>, sink: Arc<SocketSink>) {
    let (mut reader, mut writer) = stream.into_split();
    let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
    let read_sink = sink.clone();
    let read_task = tokio::spawn(async move {
        let mut buf = [0u8; 65536];
        loop {
            tokio::select! {
                _ = &mut stop_rx => break,
                res = reader.read(&mut buf) => {
                    match res {
                        Ok(0) => {
                            read_sink(SocketEvent::ReadClosed);
                            break;
                        }
                        Ok(n) => {
                            read_sink(SocketEvent::Data {
                                bytes: buf[..n].to_vec(),
                                remote_address: None,
                                remote_port: None,
                            });
                        }
                        Err(e) => {
                            read_sink(SocketEvent::ReadError(e.to_string()));
                            break;
                        }
                    }
                }
            }
        }
    });

    let mut stop_tx = Some(stop_tx);
    while let Some(cmd) = rx.recv().await {
        match cmd {
            Cmd::Write { id, bytes, .. } => {
                match writer.write_all(&bytes).await {
                    Ok(()) => sink(SocketEvent::WriteAck(id)),
                    Err(e) => sink(SocketEvent::WriteError(id, e.to_string())),
                }
            }
            Cmd::CloseRead => {
                if let Some(tx) = stop_tx.take() {
                    let _ = tx.send(());
                }
            }
            Cmd::Close => {
                if let Some(tx) = stop_tx.take() {
                    let _ = tx.send(());
                }
                let _ = writer.shutdown().await;
                break;
            }
            Cmd::JoinGroup { id, .. } | Cmd::LeaveGroup { id, .. } => {
                sink(SocketEvent::MulticastAck(id, Err("Not a UDP socket".into())));
            }
        }
    }
    if let Some(tx) = stop_tx.take() {
        let _ = tx.send(());
    }
    let _ = read_task.await;
    sink(SocketEvent::Closed);
}

pub fn open_tcp_server(local_address: String, options: TcpServerOptions, sink: SocketSink) -> SocketHandle {
    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    let sink = Arc::new(sink);
    runtime().spawn(async move {
        let port = options.local_port.unwrap_or(0);
        let addr = match resolve_one(&local_address, port).await {
            Ok(a) => a,
            Err(error) => {
                sink(SocketEvent::OpenFailed { error });
                return;
            }
        };
        let domain = if addr.is_ipv6() { Domain::IPV6 } else { Domain::IPV4 };
        let listener = (|| -> Result<TcpListener, std::io::Error> {
            let sock = Socket::new(domain, Type::STREAM, Some(Protocol::TCP))?;
            let _ = sock.set_reuse_address(true);
            if addr.is_ipv6() {
                if let Some(v6only) = options.ipv6_only {
                    let _ = sock.set_only_v6(v6only);
                }
            }
            sock.set_nonblocking(true)?;
            sock.bind(&SockAddr::from(addr))?;
            let backlog = options.backlog.unwrap_or(128).clamp(1, i32::MAX as u32) as i32;
            sock.listen(backlog)?;
            TcpListener::from_std(sock.into())
        })();
        let listener = match listener {
            Ok(l) => l,
            Err(e) => {
                sink(SocketEvent::OpenFailed { error: e.to_string() });
                return;
            }
        };
        let Ok(local) = listener.local_addr() else {
            sink(SocketEvent::OpenFailed { error: "Failed to read local address".into() });
            return;
        };
        sink(SocketEvent::TcpServerOpened {
            local_address: local.ip().to_string(),
            local_port: local.port(),
        });
        loop {
            tokio::select! {
                cmd = rx.recv() => {
                    match cmd {
                        Some(Cmd::Close) | Some(Cmd::CloseRead) | None => break,
                        _ => {}
                    }
                }
                res = listener.accept() => {
                    match res {
                        Ok((stream, remote)) => {
                            let local = stream.local_addr().unwrap_or(local);
                            let accepted = AcceptedTcp { stream, local_addr: local, remote_addr: remote };
                            sink(SocketEvent::TcpServerAccepted {
                                accepted,
                                local_address: local.ip().to_string(),
                                local_port: local.port(),
                                remote_address: remote.ip().to_string(),
                                remote_port: remote.port(),
                            });
                        }
                        Err(e) => {
                            sink(SocketEvent::ReadError(e.to_string()));
                            break;
                        }
                    }
                }
            }
        }
        sink(SocketEvent::Closed);
    });
    SocketHandle { tx }
}

pub fn open_udp(options: UdpOptions, sink: SocketSink) -> SocketHandle {
    let (tx, mut rx) = mpsc::unbounded_channel::<Cmd>();
    let sink = Arc::new(sink);
    runtime().spawn(async move {
        let connected = options.remote_address.is_some();
        let remote_addr = if let Some(ref host) = options.remote_address {
            let Some(port) = options.remote_port else {
                sink(SocketEvent::OpenFailed { error: "remotePort is required with remoteAddress".into() });
                return;
            };
            match resolve_one(host, port).await {
                Ok(a) => Some(a),
                Err(error) => {
                    sink(SocketEvent::OpenFailed { error });
                    return;
                }
            }
        } else {
            None
        };

        let bind_addr = if let Some(ref local_host) = options.local_address {
            match resolve_one(local_host, options.local_port.unwrap_or(0)).await {
                Ok(a) => a,
                Err(error) => {
                    sink(SocketEvent::OpenFailed { error });
                    return;
                }
            }
        } else if let Some(remote) = remote_addr {
            let ip: IpAddr = if remote.is_ipv6() { Ipv6Addr::UNSPECIFIED.into() } else { Ipv4Addr::UNSPECIFIED.into() };
            SocketAddr::new(ip, options.local_port.unwrap_or(0))
        } else {
            sink(SocketEvent::OpenFailed { error: "Either remoteAddress or localAddress is required".into() });
            return;
        };

        let domain = if bind_addr.is_ipv6() { Domain::IPV6 } else { Domain::IPV4 };
        let built = (|| -> Result<UdpSocket, std::io::Error> {
            let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
            if options.multicast_allow_address_sharing == Some(true) {
                sock.set_reuse_address(true)?;
                #[cfg(unix)]
                sock.set_reuse_port(true)?;
            }
            if bind_addr.is_ipv6() {
                if let Some(v6only) = options.ipv6_only {
                    let _ = sock.set_only_v6(v6only);
                }
            }
            if let Some(sz) = options.send_buffer_size {
                let _ = sock.set_send_buffer_size(sz as usize);
            }
            if let Some(sz) = options.receive_buffer_size {
                let _ = sock.set_recv_buffer_size(sz as usize);
            }
            sock.set_nonblocking(true)?;
            sock.bind(&SockAddr::from(bind_addr))?;
            let std_sock: std::net::UdpSocket = sock.into();
            if let Some(ttl) = options.multicast_time_to_live {
                let _ = std_sock.set_multicast_ttl_v4(u32::from(ttl));
            }
            if let Some(loopback) = options.multicast_loopback {
                let _ = std_sock.set_multicast_loop_v4(loopback);
                let _ = std_sock.set_multicast_loop_v6(loopback);
            }
            UdpSocket::from_std(std_sock)
        })();

        let sock = match built {
            Ok(s) => s,
            Err(e) => {
                sink(SocketEvent::OpenFailed { error: e.to_string() });
                return;
            }
        };

        if let Some(remote) = remote_addr {
            if let Err(e) = sock.connect(remote).await {
                sink(SocketEvent::OpenFailed { error: e.to_string() });
                return;
            }
        }

        let Ok(local) = sock.local_addr() else {
            sink(SocketEvent::OpenFailed { error: "Failed to read local address".into() });
            return;
        };
        sink(SocketEvent::UdpOpened {
            local_address: local.ip().to_string(),
            local_port: local.port(),
            remote_address: remote_addr.map(|r| r.ip().to_string()),
            remote_port: remote_addr.map(|r| r.port()),
        });

        let sock = Arc::new(sock);
        let (stop_tx, mut stop_rx) = oneshot::channel::<()>();
        let read_sock = sock.clone();
        let read_sink = sink.clone();
        let read_task = tokio::spawn(async move {
            let mut buf = vec![0u8; 65536];
            loop {
                tokio::select! {
                    _ = &mut stop_rx => break,
                    res = async {
                        if connected {
                            read_sock.recv(&mut buf).await.map(|n| (n, None))
                        } else {
                            read_sock.recv_from(&mut buf).await.map(|(n, addr)| (n, Some(addr)))
                        }
                    } => {
                        match res {
                            Ok((n, from)) => {
                                read_sink(SocketEvent::Data {
                                    bytes: buf[..n].to_vec(),
                                    remote_address: from.map(|a| a.ip().to_string()),
                                    remote_port: from.map(|a| a.port()),
                                });
                            }
                            Err(e) => {
                                read_sink(SocketEvent::ReadError(e.to_string()));
                                break;
                            }
                        }
                    }
                }
            }
        });

        let mut stop_tx = Some(stop_tx);
        while let Some(cmd) = rx.recv().await {
            match cmd {
                Cmd::Write { id, bytes, target } => {
                    let res = if connected {
                        sock.send(&bytes).await
                    } else if let Some((host, port)) = target {
                        match resolve_one(&host, port).await {
                            Ok(addr) => sock.send_to(&bytes, addr).await,
                            Err(e) => {
                                sink(SocketEvent::WriteError(id, e));
                                continue;
                            }
                        }
                    } else {
                        sink(SocketEvent::WriteError(id, "remoteAddress and remotePort are required for bound UDPSocket".into()));
                        continue;
                    };
                    match res {
                        Ok(_) => sink(SocketEvent::WriteAck(id)),
                        Err(e) => sink(SocketEvent::WriteError(id, e.to_string())),
                    }
                }
                Cmd::JoinGroup { id, addr } => {
                    let res = match addr.parse::<IpAddr>() {
                        Ok(IpAddr::V4(v4)) => sock.join_multicast_v4(v4, Ipv4Addr::UNSPECIFIED).map_err(|e| e.to_string()),
                        Ok(IpAddr::V6(v6)) => sock.join_multicast_v6(&v6, 0).map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    };
                    sink(SocketEvent::MulticastAck(id, res));
                }
                Cmd::LeaveGroup { id, addr } => {
                    let res = match addr.parse::<IpAddr>() {
                        Ok(IpAddr::V4(v4)) => sock.leave_multicast_v4(v4, Ipv4Addr::UNSPECIFIED).map_err(|e| e.to_string()),
                        Ok(IpAddr::V6(v6)) => sock.leave_multicast_v6(&v6, 0).map_err(|e| e.to_string()),
                        Err(e) => Err(e.to_string()),
                    };
                    sink(SocketEvent::MulticastAck(id, res));
                }
                Cmd::CloseRead => {
                    if let Some(tx) = stop_tx.take() {
                        let _ = tx.send(());
                    }
                }
                Cmd::Close => {
                    if let Some(tx) = stop_tx.take() {
                        let _ = tx.send(());
                    }
                    break;
                }
            }
        }
        if let Some(tx) = stop_tx.take() {
            let _ = tx.send(());
        }
        let _ = read_task.await;
        sink(SocketEvent::Closed);
    });
    SocketHandle { tx }
}
