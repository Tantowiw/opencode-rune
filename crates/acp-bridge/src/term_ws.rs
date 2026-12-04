//! A terminal's socket (`GET /api/experimental/persistent-pty/:id/connect`, upgraded): the
//! protocol the app's client speaks (`crates/terminal/src/persistent_pty.rs`,
//! `crates/terminal/src/connection.rs`). Out: `attached`, the replay from the cursor as binary
//! frames, `replay_complete`, then live output and control messages (`resized`,
//! `controller_changed`, `title_changed`, `exited`); a gone terminal closes with 4404 before
//! `attached`, as the official server does. In: binary frames of `input_protocol=1` (`term`).
//!
//! One thread reads the socket's bytes and the connection's thread runs the WebSocket, woken by
//! one channel for both the client's bytes and the terminal's output, so it never polls.

use std::collections::VecDeque;
use std::io::{self, BufReader, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc;

use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{Role, WebSocket};
use tungstenite::{Error, Message};

use crate::term::{Attach, Terminals, Wake};

/// Largest binary frame a replay is cut into.
const CHUNK: usize = 64 * 1024;

/// The terminal a request upgrades to, when it is a connect.
pub fn target(method: &str, segments: &[String]) -> Option<String> {
    match segments {
        [api, exp, pp, id, connect] if method == "GET" && api == "api" && exp == "experimental" && pp == "persistent-pty" && connect == "connect" => Some(id.clone()),
        _ => None,
    }
}

/// The socket's bytes: what the reader thread handed over, then the stream to write to.
struct Pipe {
    incoming: VecDeque<u8>,
    out: TcpStream,
}

impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.incoming.is_empty() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let n = self.incoming.read(buf)?;
        Ok(n)
    }
}

impl Write for Pipe {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.out.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

/// What the query asks for.
pub struct Connect {
    pub pty: String,
    pub cursor: u64,
    pub attachment: String,
    pub observer: bool,
    pub takeover: bool,
}

/// Answers the upgrade (`key` is `Sec-WebSocket-Key`) and runs the socket until either side ends.
pub fn serve(reader: BufReader<TcpStream>, mut out: TcpStream, key: &str, terms: &Terminals, c: &Connect) {
    let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
    let head = format!("HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: {accept}\r\n\r\n");
    if out.write_all(head.as_bytes()).and_then(|()| out.flush()).is_err() {
        return;
    }
    let early: VecDeque<u8> = reader.buffer().iter().copied().collect();
    let mut socket = reader.into_inner();
    let Ok(writer) = out.try_clone() else { return };
    let (tx, rx) = mpsc::channel();
    let client = tx.clone();
    let spawned = std::thread::Builder::new().name("acp-pty-socket".into()).spawn(move || {
        socket.set_read_timeout(None).ok();
        let mut buf = vec![0u8; 16 * 1024];
        while let Ok(n @ 1..) = socket.read(&mut buf) {
            if client.send(Wake::Client(buf[..n].to_vec())).is_err() {
                return;
            }
        }
        client.send(Wake::ClientGone).ok();
    });
    if spawned.is_err() {
        return;
    }
    let mut ws = WebSocket::from_raw_socket(Pipe { incoming: early, out: writer }, Role::Server, None);
    match terms.attach(&c.pty, &c.attachment, c.cursor, c.observer, c.takeover, tx) {
        Attach::Gone => close(&mut ws, 4404),
        Attach::Live { attached, replay } => {
            let sent = ws.send(Message::text(attached)).is_ok()
                && replay.chunks(CHUNK).all(|chunk| ws.send(Message::binary(chunk.to_vec())).is_ok())
                && ws.send(Message::text(r#"{"type":"replay_complete"}"#)).is_ok();
            if sent {
                run(&mut ws, &rx, terms, c);
            }
            terms.detach(&c.pty, &c.attachment);
        }
    }
    out.shutdown(Shutdown::Both).ok();
}

fn run(ws: &mut WebSocket<Pipe>, rx: &mpsc::Receiver<Wake>, terms: &Terminals, c: &Connect) {
    for wake in rx {
        let sent = match wake {
            Wake::Bytes(bytes) => ws.send(Message::binary(bytes)),
            Wake::Text(text) => ws.send(Message::text(text)),
            Wake::Close(code) => return close(ws, code),
            Wake::ClientGone => return,
            Wake::Client(bytes) => {
                ws.get_mut().incoming.extend(bytes);
                loop {
                    match ws.read() {
                        Ok(Message::Binary(frame)) => terms.frame(&c.pty, &c.attachment, &frame),
                        Ok(Message::Close(_)) => {
                            ws.flush().ok();
                            return;
                        }
                        Ok(_) => {}
                        Err(Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(_) => return,
                    }
                }
                // A pong or a close reply the reads queued.
                match ws.flush() {
                    Err(Error::Io(e)) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
                    other => other,
                }
            }
        };
        if sent.is_err() {
            return;
        }
    }
}

fn close(ws: &mut WebSocket<Pipe>, code: u16) {
    ws.close(Some(CloseFrame { code: CloseCode::from(code), reason: "".into() })).ok();
    ws.flush().ok();
}