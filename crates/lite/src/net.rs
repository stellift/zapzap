use crate::history::Link;
use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::sync::Arc;
use std::time::Duration;

pub type Tls = StreamOwned<ClientConnection, TcpStream>;

const HOST: &str = "web.whatsapp.com";
const MAX_SCRIPT: usize = 1 << 20;
const MAX_MESSAGE: usize = 1 << 25;

fn connect(host: &str) -> io::Result<Tls> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let roots = RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(io::Error::other)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.max_fragment_size = Some(4096);
    let name = ServerName::try_from(host.to_string()).map_err(io::Error::other)?;
    let mut connection = ClientConnection::new(Arc::new(config), name).map_err(io::Error::other)?;
    connection.set_buffer_limit(Some(8192));
    crate::idle::release_code();
    let mut socket = TcpStream::connect((host, 443))?;
    socket.set_read_timeout(Some(Duration::from_secs(30)))?;
    handshake(&mut connection, &mut socket)?;
    Ok(StreamOwned::new(connection, socket))
}

fn handshake(connection: &mut ClientConnection, socket: &mut TcpStream) -> io::Result<()> {
    while connection.is_handshaking() || connection.wants_write() {
        while connection.wants_write() {
            connection.write_tls(socket)?;
        }
        if connection.is_handshaking() {
            if connection.read_tls(socket)? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            crate::idle::release_code();
            if let Err(error) = connection.process_new_packets() {
                let _ = connection.write_tls(socket);
                return Err(io::Error::new(io::ErrorKind::InvalidData, error));
            }
            crate::idle::release_code();
        }
    }
    Ok(())
}

pub fn open_media(host: &str) -> io::Result<Link> {
    let tls = connect(host)?;
    let descriptor = crate::platform::socket_descriptor(&tls.sock);
    Ok(Link { stream: Box::new(tls), descriptor })
}

pub fn latest_script() -> io::Result<String> {
    let mut tls = connect(HOST)?;
    write!(tls, "GET /sw.js HTTP/1.1\r\nHost: {HOST}\r\nUser-Agent: Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36\r\nSec-Fetch-Site: none\r\nAccept: */*\r\nConnection: close\r\n\r\n")?;
    let mut body = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match tls.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => body.extend_from_slice(&chunk[..n]),
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error),
        }
        if body.len() > MAX_SCRIPT {
            break;
        }
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

pub struct WebSocket(Tls);

impl WebSocket {
    pub fn open(key: &str) -> io::Result<Self> {
        let mut tls = connect(HOST)?;
        write!(tls, "GET /ws/chat HTTP/1.1\r\nHost: {HOST}\r\nOrigin: https://{HOST}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {key}\r\nSec-WebSocket-Version: 13\r\n\r\n")?;
        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            let mut byte = [0u8];
            tls.read_exact(&mut byte)?;
            head.push(byte[0]);
            if head.len() > 8192 {
                return Err(io::Error::other("oversized upgrade response"));
            }
        }
        if !head.starts_with(b"HTTP/1.1 101") {
            return Err(io::Error::other("the server refused the websocket"));
        }
        Ok(WebSocket(tls))
    }

    pub fn has_buffered(&mut self) -> io::Result<bool> {
        let state = self.0.conn.process_new_packets().map_err(io::Error::other)?;
        Ok(state.plaintext_bytes_to_read() > 0)
    }

    pub fn descriptor(&self) -> i32 {
        crate::platform::socket_descriptor(&self.0.sock)
    }

    pub fn send(&mut self, opcode: u8, payload: &[u8], mask: [u8; 4]) -> io::Result<()> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        match payload.len() {
            n @ 0..=125 => frame.push(0x80 | n as u8),
            n @ 126..=65535 => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(n as u16).to_be_bytes());
            }
            n => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(n as u64).to_be_bytes());
            }
        }
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.0.write_all(&frame)?;
        self.0.flush()
    }

    pub fn receive(&mut self) -> io::Result<(u8, Vec<u8>)> {
        read_message(&mut self.0)
    }
}

fn read_message(stream: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head)?;
    let len = match head[1] & 0x7f {
        126 => {
            let mut bytes = [0u8; 2];
            stream.read_exact(&mut bytes)?;
            u16::from_be_bytes(bytes) as usize
        }
        127 => {
            let mut bytes = [0u8; 8];
            stream.read_exact(&mut bytes)?;
            u64::from_be_bytes(bytes) as usize
        }
        n => n as usize,
    };
    if len > MAX_MESSAGE || head[1] & 0x80 != 0 {
        return Err(io::Error::other("unexpected websocket frame"));
    }
    let mut payload = vec![0; len];
    stream.read_exact(&mut payload)?;
    Ok((head[0] & 0x0f, payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(kind: u8, len: u64, sent: usize) -> io::Result<(u8, Vec<u8>)> {
        let mut bytes = vec![kind, 127];
        bytes.extend_from_slice(&len.to_be_bytes());
        bytes.resize(10 + sent, 7);
        read_message(&mut bytes.as_slice())
    }

    #[test]
    fn a_packet_as_large_as_the_protocol_allows_is_read() {
        let largest = (1 << 24) + 2;
        let (kind, data) = message(0x82, largest as u64, largest).unwrap();
        assert_eq!((kind, data.len()), (2, largest));
        assert!(message(0x82, 1 << 40, 16).is_err());
        assert!(message(0x82, 32, 16).is_err());
        assert!(read_message(&mut [0x82, 0x81, 0, 0, 0, 0, 1].as_slice()).is_err());
    }
}
