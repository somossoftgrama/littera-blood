//! Live pseudoterminal for the frontend.
//!
//! `portable-pty` gives ConPTY on Windows and `openpty` on Unix, so the same
//! code runs on all three platforms. The reader thread forwards raw bytes to
//! the UI thread through a channel; writes go straight to the master.

use std::io::{Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};

use portable_pty::{native_pty_system, Child, CommandBuilder, MasterPty, PtySize};

pub struct Pty {
    master: Box<dyn MasterPty + Send>,
    child: Box<dyn Child + Send + Sync>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    tx: Sender<Vec<u8>>,
    rx: Option<Receiver<Vec<u8>>>,
    reader: Option<std::thread::JoinHandle<()>>,
}

impl Pty {
    /// Spawn `program` (the user's shell by default) at the given size.
    pub fn spawn(program: &str, cols: u16, rows: u16) -> std::io::Result<Pty> {
        Pty::spawn_with_args(program, &[], cols, rows)
    }

    /// Spawn `program` with arguments at the given size.
    pub fn spawn_with_args(
        program: &str,
        args: &[&str],
        cols: u16,
        rows: u16,
    ) -> std::io::Result<Pty> {
        Pty::spawn_inner(program, args, cols, rows, None)
    }

    /// Spawn `program` with an explicit `TERM` value from the config.
    pub fn spawn_with_term(
        program: &str,
        cols: u16,
        rows: u16,
        term: &str,
    ) -> std::io::Result<Pty> {
        Pty::spawn_inner(program, &[], cols, rows, Some(term))
    }

    fn spawn_inner(
        program: &str,
        args: &[&str],
        cols: u16,
        rows: u16,
        term: Option<&str>,
    ) -> std::io::Result<Pty> {
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(PtySize {
                rows: rows.max(1),
                cols: cols.max(1),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| std::io::Error::other(e.to_string()))?;

        let mut cmd = CommandBuilder::new(program);
        for a in args {
            cmd.arg(a);
        }
        match term {
            Some(value) if !value.is_empty() => {
                cmd.env("TERM", value);
            }
            _ => {
                if std::env::var("TERM").is_err() {
                    cmd.env("TERM", "xterm-256color");
                }
            }
        }
        let child = pair
            .slave
            .spawn_command(cmd)
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        drop(pair.slave);

        let mut reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| std::io::Error::other(e.to_string()))?;

        let (tx, rx) = channel::<Vec<u8>>();
        let reader_tx = tx.clone();
        let reader = std::thread::Builder::new()
            .name("littera-pty-reader".into())
            .spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if reader_tx.send(buf[..n].to_vec()).is_err() {
                                break;
                            }
                        }
                        Err(_) => break,
                    }
                }
            })?;

        Ok(Pty {
            master: pair.master,
            child,
            writer: Arc::new(Mutex::new(writer)),
            tx,
            rx: Some(rx),
            reader: Some(reader),
        })
    }

    /// Channel of raw output bytes coming from the child process.
    pub fn output(&self) -> &Receiver<Vec<u8>> {
        self.rx.as_ref().expect("receiver taken")
    }

    pub fn take_output(&mut self) -> Option<Receiver<Vec<u8>>> {
        self.rx.take()
    }

    pub fn write(&self, bytes: &[u8]) {
        if let Ok(mut w) = self.writer.lock() {
            let _ = w.write_all(bytes);
            let _ = w.flush();
        }
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        let _ = self.master.resize(PtySize {
            rows: rows.max(1),
            cols: cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        });
    }

    /// True while the child process is still running.
    pub fn is_running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        let _ = self.child.kill();
        // Dropping the sender unblocks the reader thread's send path.
        let _ = self.tx.send(Vec::new());
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pty_delivers_child_output() {
        let program = if cfg!(windows) { "cmd" } else { "/bin/sh" };
        let mut pty = match Pty::spawn(program, 80, 24) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("no pty available: {e}");
                return;
            }
        };
        if cfg!(windows) {
            pty.write(b"echo pty-alive\r\n");
        } else {
            pty.write(b"echo pty-alive\n");
        }
        let rx = pty.take_output().unwrap();
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(std::time::Duration::from_millis(250)) {
                Ok(chunk) => {
                    seen.extend_from_slice(&chunk);
                    if String::from_utf8_lossy(&seen).contains("pty-alive") {
                        break;
                    }
                }
                Err(_) => continue,
            }
        }
        let text = String::from_utf8_lossy(&seen);
        assert!(
            text.contains("pty-alive"),
            "expected shell echo in pty output, got {text:?}"
        );
    }

    #[test]
    fn term_from_config_reaches_the_child() {
        if cfg!(windows) {
            return;
        }
        let Ok(mut pty) = Pty::spawn_with_term("/bin/sh", 40, 4, "xterm-littera-test") else {
            return;
        };
        let rx = pty.take_output().unwrap();
        pty.write(b"echo $TERM\n");
        let mut seen = Vec::new();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            match rx.recv_timeout(std::time::Duration::from_millis(200)) {
                Ok(chunk) => {
                    seen.extend_from_slice(&chunk);
                    if String::from_utf8_lossy(&seen).contains("xterm-littera-test") {
                        break;
                    }
                }
                Err(_) => continue,
            }
        }
        let text = String::from_utf8_lossy(&seen);
        assert!(
            text.contains("xterm-littera-test"),
            "TERM not passed: {text:?}"
        );
    }

    #[test]
    fn pty_output_reaches_the_blood_grid() {
        if cfg!(windows) {
            // The shell quoting in this test assumes a Unix `sh`.
            return;
        }
        let _rt = crate::Runtime::enter();
        let mut pty = match Pty::spawn_with_args("/bin/sh", &["-c", "printf 'from-pty'"], 40, 4) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("no pty available: {e}");
                return;
            }
        };

        let mut term = crate::Terminal::new(4, 40);
        let rx = pty.take_output().unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let mut fed = 0usize;
        while std::time::Instant::now() < deadline && fed < "from-pty".len() {
            if let Ok(chunk) = rx.recv_timeout(std::time::Duration::from_millis(200)) {
                term.feed(&chunk);
                fed += chunk.len();
            }
        }
        let text = term.render().join("\n");
        assert!(
            text.contains("from-pty"),
            "expected pty bytes on the blood grid, got {text:?}"
        );
    }
}
