use bytes::Bytes;
use dimpl::{Config, Dtls, DtlsCertificate, Output};
use sctp_proto::{
    Association, AssociationHandle, ClientConfig, DatagramEvent, Endpoint, EndpointConfig, Event,
    Payload, PayloadProtocolIdentifier, ReliabilityType, TransportConfig,
};
use std::io;
use std::net::{SocketAddr, UdpSocket};
use std::os::fd::{AsRawFd, RawFd};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DATAGRAM: usize = 2048;
const MTU: usize = 1150;
const MAX_MESSAGE: u32 = 4096;
const RECEIVE_BUFFER: u32 = 64 * 1024;
const MAX_WAITING: usize = 32 * 1024;
const QUIET: Duration = Duration::from_secs(60);

type Outcome<T> = Result<T, String>;

pub struct Relay {
    socket: UdpSocket,
    address: SocketAddr,
    dtls: Dtls,
    endpoint: Endpoint,
    association: Option<(AssociationHandle, Association)>,
    buffer: Vec<u8>,
    open: bool,
    wake: Instant,
}

pub fn certificate() -> Outcome<DtlsCertificate> {
    dimpl::certificate::generate_self_signed_certificate().map_err(|error| error.to_string())
}

fn failed(error: impl std::fmt::Display) -> String {
    error.to_string()
}

impl Relay {
    pub fn dial(address: SocketAddr, certificate: DtlsCertificate) -> Outcome<Self> {
        let any = if address.is_ipv6() {
            "[::]:0"
        } else {
            "0.0.0.0:0"
        };
        let socket = UdpSocket::bind(any).map_err(failed)?;
        socket.connect(address).map_err(failed)?;
        socket.set_nonblocking(true).map_err(failed)?;
        let config = Config::builder()
            .mtu(MTU)
            .srtp_profiles(&[])
            .build()
            .map_err(failed)?;
        let now = Instant::now();
        let mut dtls = Dtls::new_12(Arc::new(config), certificate, now);
        dtls.set_active(true);
        dtls.handle_timeout(now).map_err(failed)?;
        let mut relay = Relay {
            socket,
            address,
            dtls,
            endpoint: Endpoint::new(Arc::new(EndpointConfig::new()), None),
            association: None,
            buffer: vec![0; DATAGRAM],
            open: false,
            wake: now,
        };
        relay.pump(&mut Vec::new())?;
        Ok(relay)
    }

    pub fn descriptor(&self) -> RawFd {
        self.socket.as_raw_fd()
    }

    pub fn deadline(&self) -> Instant {
        self.wake
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn advance(&mut self, received: &mut Vec<Bytes>) -> Outcome<bool> {
        let mut heard = false;
        loop {
            let now = Instant::now();
            self.dtls.handle_timeout(now).map_err(failed)?;
            let mut datagram = [0; DATAGRAM];
            match self.socket.recv(&mut datagram) {
                Ok(size) => {
                    heard = true;
                    self.dtls.handle_packet(&datagram[..size]).map_err(failed)?;
                    self.pump(received)?;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if self.open => {
                    eprintln!("the relay cannot be read: {error}");
                    break;
                }
                Err(error) => return Err(failed(error)),
            }
        }
        self.pump(received)?;
        Ok(heard)
    }

    pub fn send(&mut self, packet: &[u8]) -> Outcome<()> {
        let Some((_, association)) = self.association.as_mut().filter(|_| self.open) else {
            return Ok(());
        };
        let mut stream = association.stream(0).map_err(failed)?;
        if stream.buffered_amount().map_err(failed)? < MAX_WAITING {
            stream.write(packet).map_err(failed)?;
        }
        Ok(())
    }

    pub fn flush(&mut self) -> Outcome<()> {
        self.pump(&mut Vec::new())
    }

    pub fn close(mut self) {
        if self.dtls.close().is_ok() {
            let _ = self.pump(&mut Vec::new());
        }
    }

    fn pump(&mut self, received: &mut Vec<Bytes>) -> Outcome<()> {
        loop {
            self.drain_dtls()?;
            if !self.drive_association(received)? {
                return Ok(());
            }
        }
    }

    fn drain_dtls(&mut self) -> Outcome<()> {
        self.wake = Instant::now() + QUIET;
        loop {
            match self.dtls.poll_output(&mut self.buffer) {
                Output::Packet(packet) => match self.socket.send(packet) {
                    Err(error)
                        if !self.open && error.kind() == io::ErrorKind::ConnectionRefused =>
                    {
                        return Err(failed(error));
                    }
                    _ => {}
                },
                Output::BufferTooSmall { needed } => self.buffer.resize(needed, 0),
                Output::Timeout(at) => {
                    self.wake = self.wake.min(at);
                    return Ok(());
                }
                Output::Connected => self.associate()?,
                Output::ApplicationData(data) => {
                    let data = Bytes::copy_from_slice(data);
                    let event =
                        self.endpoint
                            .handle(Instant::now(), self.address, None, None, data);
                    if let (
                        Some((_, association)),
                        Some((_, DatagramEvent::AssociationEvent(event))),
                    ) = (self.association.as_mut(), event)
                    {
                        association.handle_event(event);
                    }
                }
                Output::CloseNotify => return Err("the relay closed the connection".into()),
                _ => {}
            }
        }
    }

    fn associate(&mut self) -> Outcome<()> {
        if self.association.is_some() {
            return Ok(());
        }
        let mut config = ClientConfig::new();
        config.transport = Arc::new(
            TransportConfig::default()
                .with_max_receive_buffer_size(RECEIVE_BUFFER)
                .with_max_message_size(MAX_MESSAGE),
        );
        let association = self
            .endpoint
            .connect(Instant::now(), config, self.address)
            .map_err(failed)?;
        self.association = Some(association);
        Ok(())
    }

    fn drive_association(&mut self, received: &mut Vec<Bytes>) -> Outcome<bool> {
        let Some((_, association)) = self.association.as_mut() else {
            return Ok(false);
        };
        let now = Instant::now();
        if association.poll_timeout().is_some_and(|at| at <= now) {
            association.handle_timeout(now);
        }
        while let Some(event) = association.poll() {
            match event {
                Event::Connected => {
                    let mut stream = association
                        .open_stream(0, PayloadProtocolIdentifier::Binary)
                        .map_err(failed)?;
                    stream
                        .set_reliability_params(true, ReliabilityType::Rexmit, 0)
                        .map_err(failed)?;
                    self.open = true;
                }
                Event::AssociationLost { .. } => {
                    return Err("the relay dropped the connection".into());
                }
                _ => {}
            }
        }
        if self.open {
            let mut stream = association.stream(0).map_err(failed)?;
            while let Some(chunks) = stream.read().map_err(failed)? {
                let mut message = vec![0; chunks.len()];
                let size = chunks.read(&mut message).map_err(failed)?;
                message.truncate(size);
                received.push(message.into());
            }
        }
        let mut wrote = false;
        while let Some(transmit) = association.poll_transmit(now) {
            if let Payload::RawEncode(packets) = transmit.payload {
                for packet in packets {
                    self.dtls.send_application_data(&packet).map_err(failed)?;
                    wrote = true;
                }
            }
        }
        if let Some(at) = association.poll_timeout() {
            self.wake = self.wake.min(at);
        }
        Ok(wrote)
    }
}
