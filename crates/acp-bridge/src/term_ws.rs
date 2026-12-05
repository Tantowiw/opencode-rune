//! A terminal's socket (`GET /api/experimental/persistent-pty/:id/connect`, upgraded): the
//! protocol the app's client speaks (`crates/terminal/src/persistent_pty.rs`,
//! `crates/terminal/src/connection.rs`). Out: `attached`, the replay from the cursor as binary
//! frames, `replay_complete`, then live output and control messages (`resized`,
//! `controller_changed`, `title_changed`, `exited`); a gone terminal closes with 4404 before
//! `attached`, as the official server does. In: binary frames of `input_protocol=1` (`term`).
//!
//! Two threads: the reader decodes the client's frames and hands their input straight to the
//! terminal, so keys never wait behind output; the connection's thread sends, pulling output from
//! its own position when poked ([`crate::term::Wake`]), so a slow client holds only itself back.

use std::io::{self, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::mpsc::{self, Sender};

use tungstenite::protocol::frame::CloseFrame;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::protocol::{Role, WebSocket};
use tungstenite::Message;

use crate::term::{Attach, Pull, Slot, Term, Terminals, Wake};

/// The terminal a request upgrades to, when it is a connect.
pub fn target(method: &str, segments: &[String]) -> Option<String> {
    match segments {
        [api, exp, pp, id, connect] if method == "GET" && api == "api" && exp == "experimental" && pp == "persistent-pty" && connect == "connect" => Some(id.clone()),
        _ => None,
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

/// The sending side: writes only.
struct Out(TcpStream);

impl Read for Out {
    fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
        Err(io::ErrorKind::WouldBlock.into())
    }
}

impl Write for Out {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush()
    }
}

/// The reading side: what was read with the request's head first, then the socket. What it
/// writes (a pong, a close reply) goes to the sending side to send between frames.
struct In {
    early: io::Cursor<Vec<u8>>,
    socket: TcpStream,
    send: Sender<Wake>,
}

impl Read for In {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.early.read(buf)? {
            0 => self.socket.read(buf),
            n => Ok(n),
        }
    }
}

impl Write for In {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.send.send(Wake::Raw(buf.to_vec())).map_err(|_| io::Error::from(io::ErrorKind::BrokenPipe))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Answers the upgrade (`key` is `Sec-WebSocket-Key`) and runs the socket until either side ends.
/// `early` is what was read past the request's head; `slot` is the socket's place, held till then.
pub fn serve(socket: TcpStream, early: Vec<u8>, key: &str, terms: &Terminals, c: &Connect, slot: Slot<'_>) {
    let accept = tungstenite::handshake::derive_accept_key(key.as_bytes());
    let head = format!("HTTP/1.1 101 Switching Protocols\r\nupgrade: websocket\r\nconnection: Upgrade\r\nsec-websocket-accept: {accept}\r\n\r\n");
    let Ok(mut out) = socket.try_clone() else { return };
    if out.write_all(head.as_bytes()).and_then(|()| out.flush()).is_err() {
        return;
    }
    let mut ws = WebSocket::from_raw_socket(Out(out), Role::Server, None);
    let (tx, rx) = mpsc::channel();
    match terms.attach(&c.pty, &c.attachment, c.observer, c.takeover, tx.clone()) {
        Attach::Gone => close(&mut ws, 4404),
        Attach::Live { term, serial, attached, poked } => {
            let (reads, socket_read) = (term.clone(), socket.try_clone());
            let reader = socket_read.ok().and_then(|socket| {
                std::thread::Builder::new().name("acp-pty-socket".into()).spawn(move || read(&reads, serial, In { early: io::Cursor::new(early), socket, send: tx })).ok()
            });
            if reader.is_some() {
                let mut sent = c.cursor;
                let started = ws.send(Message::text(attached)).is_ok() && drain(&mut ws, &term, &mut sent) && ws.send(Message::text(r#"{"type":"replay_complete"}"#)).is_ok();
                if started {
                    run(&mut ws, &rx, &term, &mut sent, &poked);
                }
            }
            term.detach(serial);
        }
    }
    socket.shutdown(Shutdown::Both).ok();
    drop(slot);
}

/// The reader: the client's frames until it closes or the socket ends.
fn read(term: &Term, serial: u64, input: In) {
    let send = input.send.clone();
    let mut ws = WebSocket::from_raw_socket(input, Role::Server, None);
    loop {
        match ws.read() {
            Ok(Message::Binary(frame)) => term.frame(serial, &frame),
            Ok(Message::Close(_)) => {
                ws.flush().ok();
                break;
            }
            // A ping's pong goes out through `In`.
            Ok(_) => drop(ws.flush()),
            Err(_) => break,
        }
    }
    send.send(Wake::ClientGone).ok();
}

fn run(ws: &mut WebSocket<Out>, rx: &mpsc::Receiver<Wake>, term: &Term, sent: &mut u64, poked: &std::sync::atomic::AtomicBool) {
    for wake in rx {
        let ok = match wake {
            Wake::Poke => {
                poked.store(false, std::sync::atomic::Ordering::Release);
                drain(ws, term, sent)
            }
            // A message comes after the output written before it.
            Wake::Text(text) => drain(ws, term, sent) && ws.send(Message::text(text)).is_ok(),
            Wake::Close(code) => {
                drain(ws, term, sent);
                return close(ws, code);
            }
            Wake::Raw(bytes) => ws.get_mut().0.write_all(&bytes).is_ok(),
            Wake::ClientGone => return,
        };
        if !ok {
            return;
        }
    }
}

/// Sends the output from `sent` on; false when the socket failed.
fn drain(ws: &mut WebSocket<Out>, term: &Term, sent: &mut u64) -> bool {
    loop {
        let result = match term.pull(*sent) {
            Pull::UpToDate => return true,
            Pull::Bytes(bytes) => {
                *sent += bytes.len() as u64;
                ws.send(Message::binary(bytes))
            }
            Pull::Behind { reset, tail } => {
                *sent = tail;
                ws.send(Message::text(reset))
            }
        };
        if result.is_err() {
            return false;
        }
    }
}

fn close(ws: &mut WebSocket<Out>, code: u16) {
    ws.close(Some(CloseFrame { code: CloseCode::from(code), reason: "".into() })).ok();
    ws.flush().ok();
}