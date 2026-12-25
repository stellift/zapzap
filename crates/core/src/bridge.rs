use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};

pub fn bridge(mut source: impl Read + Send + 'static) -> io::Result<TcpStream> {
    let (mut writer, reader) = pair()?;
    std::thread::Builder::new().stack_size(64 * 1024).spawn(move || {
        let mut chunk = [0u8; 512];
        while let Ok(count) = source.read(&mut chunk) {
            if count == 0 || writer.write_all(&chunk[..count]).is_err() {
                break;
            }
        }
    })?;
    Ok(reader)
}

pub fn pair() -> io::Result<(TcpStream, TcpStream)> {
    let listener = TcpListener::bind(("127.0.0.1", 0))?;
    let writer = TcpStream::connect(listener.local_addr()?)?;
    loop {
        let (reader, from) = listener.accept()?;
        if from == writer.local_addr()? {
            return Ok((writer, reader));
        }
    }
}
