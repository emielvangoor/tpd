//! Byte relays between unix sockets and TCP, for development: tpd runs in a macOS guest VM while
//! the Linux VM runs on the host, so waypipe and agent connections cross the VM's network.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::net::{UnixListener, UnixStream};
use std::thread;

use anyhow::{Context, Result, bail};

enum Stream {
    Unix(UnixStream),
    Tcp(TcpStream),
}

impl Stream {
    fn connect(address: &str) -> Result<Self> {
        Ok(match address.split_once(':') {
            Some(("unix", path)) => Stream::Unix(UnixStream::connect(path).with_context(|| format!("connect {path}"))?),
            Some(("tcp", host)) => {
                let stream = TcpStream::connect(host).with_context(|| format!("connect {host}"))?;
                stream.set_nodelay(true)?;
                Stream::Tcp(stream)
            }
            _ => bail!("address must be unix:PATH or tcp:HOST:PORT, not {address:?}"),
        })
    }

    fn try_clone(&self) -> std::io::Result<Self> {
        Ok(match self {
            Stream::Unix(s) => Stream::Unix(s.try_clone()?),
            Stream::Tcp(s) => Stream::Tcp(s.try_clone()?),
        })
    }

    fn shutdown(&self) {
        let _ = match self {
            Stream::Unix(s) => s.shutdown(Shutdown::Both),
            Stream::Tcp(s) => s.shutdown(Shutdown::Both),
        };
    }

    /// File descriptors cross unix sockets only; waypipe and the agent send none.
    fn reader(&self) -> std::io::Result<Box<dyn Read + Send>> {
        Ok(match self.try_clone()? {
            Stream::Unix(s) => Box::new(s),
            Stream::Tcp(s) => Box::new(s),
        })
    }

    fn writer(&self) -> std::io::Result<Box<dyn Write + Send>> {
        Ok(match self.try_clone()? {
            Stream::Unix(s) => Box::new(s),
            Stream::Tcp(s) => Box::new(s),
        })
    }
}

/// Copies both directions until either side closes, then closes both.
fn pump(a: Stream, b: Stream) -> std::io::Result<()> {
    let (mut a_in, mut a_out, mut b_in, mut b_out) = (a.reader()?, a.writer()?, b.reader()?, b.writer()?);
    let a_close = a.try_clone()?;
    let b_close = b.try_clone()?;
    let forward = thread::spawn(move || {
        let _ = std::io::copy(&mut a_in, &mut b_out);
        a_close.shutdown();
        b_close.shutdown();
    });
    let _ = std::io::copy(&mut b_in, &mut a_out);
    a.shutdown();
    b.shutdown();
    let _ = forward.join();
    Ok(())
}

/// Accepts on `from` (unix:PATH or tcp:HOST:PORT) and connects each client to `to`.
pub fn serve(from: &str, to: &str) -> Result<()> {
    let banner = format!("tpd-linux relay: {from} → {to}");
    let to = to.to_owned();
    let handle = move |client: Stream| {
        let to = to.clone();
        thread::spawn(move || match Stream::connect(&to) {
            Ok(target) => {
                let _ = pump(client, target);
            }
            Err(error) => {
                eprintln!("tpd-linux relay: {error:#}");
                client.shutdown();
            }
        });
    };
    match from.split_once(':') {
        Some(("unix", path)) => {
            let _ = std::fs::remove_file(path);
            let listener = UnixListener::bind(path).with_context(|| format!("listen {path}"))?;
            eprintln!("{banner}");
            for client in listener.incoming() {
                handle(Stream::Unix(client?));
            }
        }
        Some(("tcp", address)) => {
            let listener = TcpListener::bind(address).with_context(|| format!("listen {address}"))?;
            eprintln!("{banner}");
            for client in listener.incoming() {
                let client = client?;
                client.set_nodelay(true)?;
                handle(Stream::Tcp(client));
            }
        }
        _ => bail!("address must be unix:PATH or tcp:HOST:PORT, not {from:?}"),
    }
    Ok(())
}

/// Sends `message` and returns the first reply line.
pub fn request(address: &str, message: &str) -> Result<String> {
    let stream = Stream::connect(address)?;
    stream.writer()?.write_all(message.as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream.reader()?).read_line(&mut line)?;
    Ok(line.trim_end().to_owned())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::net::UnixStream;
    use std::path::PathBuf;
    use std::thread;
    use std::time::Duration;

    fn socket_path(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("tpd-linux-test-{}-{name}.sock", std::process::id()))
    }

    /// A unix relay in front of a TCP server that answers each connection with `reply`. The
    /// readiness probe is relayed too: the server serves connections independently and drops
    /// the probe's failed exchange.
    fn relay_to_server(name: &str, reply: fn(&mut std::net::TcpStream) -> std::io::Result<()>) -> PathBuf {
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let target = format!("tcp:{}", server.local_addr().unwrap());
        thread::spawn(move || {
            for mut stream in server.incoming().flatten() {
                thread::spawn(move || reply(&mut stream));
            }
        });
        let path = socket_path(name);
        let from = format!("unix:{}", path.display());
        thread::spawn(move || super::serve(&from, &target));
        while UnixStream::connect(&path).is_err() {
            thread::sleep(Duration::from_millis(5));
        }
        path
    }

    #[test]
    fn carries_bytes_both_ways_between_unix_and_tcp() {
        let path = relay_to_server("echo", |stream| {
            let mut buffer = [0; 5];
            stream.read_exact(&mut buffer)?;
            stream.write_all(&buffer)
        });
        let mut client = UnixStream::connect(&path).unwrap();
        client.write_all(b"hello").unwrap();
        let mut echoed = [0; 5];
        client.read_exact(&mut echoed).unwrap();
        assert_eq!(&echoed, b"hello");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn closes_the_client_when_the_target_closes() {
        let path = relay_to_server("close", |stream| stream.write_all(b"bye"));
        let mut client = UnixStream::connect(&path).unwrap();
        client.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let mut received = Vec::new();
        client.read_to_end(&mut received).unwrap();
        assert_eq!(received, b"bye");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn request_returns_the_first_reply_line() {
        let path = relay_to_server("request", |stream| {
            let mut line = [0; 5];
            stream.read_exact(&mut line)?;
            assert_eq!(&line, b"foot\n");
            stream.write_all(b"ok 42\nignored\n")
        });
        let reply = super::request(&format!("unix:{}", path.display()), "foot\n").unwrap();
        assert_eq!(reply, "ok 42");
        let _ = std::fs::remove_file(path);
    }
}
