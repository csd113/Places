//! Bounded diagnostics and process-tree ownership for the isolated player.

use std::io::Read;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const DIAGNOSTIC_BYTES: usize = 16 * 1024;
const OUTPUT_DRAIN_GRACE: Duration = Duration::from_secs(1);

#[cfg(unix)]
#[path = "containment_unix.rs"]
mod containment;
#[cfg(windows)]
#[path = "containment_windows.rs"]
mod containment;

#[cfg(not(any(unix, windows)))]
#[path = "containment_unsupported.rs"]
mod containment;

struct InterruptiblePipe<R> {
    stream: R,
    stop: Arc<AtomicBool>,
}
impl<R: containment::Pipe> Read for InterruptiblePipe<R> {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        containment::read(&mut self.stream, buffer, &self.stop)
    }
}

#[derive(Clone, Default)]
pub(super) struct Capture {
    pub diagnostics: String,
}

impl Capture {
    fn diagnostic(&mut self, line: &[u8]) {
        let text = String::from_utf8_lossy(line);
        self.diagnostics.extend(text.chars().map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        }));
        self.diagnostics.push('\n');
        let excess = self.diagnostics.len().saturating_sub(DIAGNOSTIC_BYTES);
        if excess > 0 {
            let boundary = self
                .diagnostics
                .char_indices()
                .map(|(index, _)| index)
                .find(|index| *index >= excess)
                .unwrap_or(self.diagnostics.len());
            drop(self.diagnostics.drain(..boundary));
        }
    }
}

pub(super) struct CapturedChild {
    child: Option<Child>,
    capture: Arc<Mutex<Capture>>,
    readers: Vec<std::thread::JoinHandle<()>>,
    reader_stop: Arc<AtomicBool>,
    tree: Option<containment::Containment>,
    stop_requested: Option<Instant>,
    exited: Option<Instant>,
    terminated: Option<Instant>,
}

impl CapturedChild {
    pub fn spawn(command: &mut Command) -> Result<Self, String> {
        let _configured = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        containment::configure(command);
        let mut child = command
            .spawn()
            .map_err(|error| format!("Could not start tool: {error}"))?;
        let tree = match containment::Containment::new(&child) {
            Ok(tree) => tree,
            Err(error) => {
                let _killed = child.kill();
                let _reaped = child.wait();
                return Err(format!("Could not contain tool: {error}"));
            }
        };
        let output = child.stdout.take();
        let errors = child.stderr.take();
        let mut process = Self {
            child: Some(child),
            capture: Arc::new(Mutex::new(Capture::default())),
            readers: Vec::with_capacity(2),
            reader_stop: Arc::new(AtomicBool::new(false)),
            tree: Some(tree),
            stop_requested: None,
            exited: None,
            terminated: None,
        };
        process.reader(output.ok_or("Player stdout was not piped")?)?;
        process.reader(errors.ok_or("Player stderr was not piped")?)?;
        Ok(process)
    }

    fn reader(&mut self, stream: impl containment::Pipe + Send + 'static) -> Result<(), String> {
        // Windows polls the existing pipe with PeekNamedPipe, without setup.
        #[cfg(not(windows))]
        containment::configure_pipe(&stream)
            .map_err(|error| format!("Could not configure tool output: {error}"))?;
        let interruptible = InterruptiblePipe {
            stream,
            stop: Arc::clone(&self.reader_stop),
        };
        let capture = Arc::clone(&self.capture);
        let reader = std::thread::Builder::new()
            .name("editor-tool-output".into())
            .spawn(move || read_stream(interruptible, &capture))
            .map_err(|error| format!("Could not read tool output: {error}"))?;
        self.readers.push(reader);
        Ok(())
    }

    pub fn capture(&self) -> Capture {
        self.capture.lock().map_or_else(
            |_| Capture {
                diagnostics: "Player feedback lock failed".into(),
            },
            |capture| capture.clone(),
        )
    }

    pub fn stop(&mut self) {
        if self.stop_requested.is_none() {
            self.stop_requested = Some(Instant::now());
            // Play export owns the sole writer. EOF becomes a normal SDL Quit
            // in the player. Let an in-flight single-shot import finish first.
            if let Some(child) = &mut self.child {
                drop(child.stdin.take());
            }
        }
    }

    fn terminate(&mut self) -> Result<(), String> {
        if self.terminated.is_none() {
            if let Some(tree) = &self.tree {
                tree.terminate()
                    .map_err(|error| format!("Could not terminate tool operation: {error}"))?;
            }
            self.terminated = Some(Instant::now());
        }
        Ok(())
    }

    pub fn poll(&mut self) -> Result<Option<ExitStatus>, String> {
        let Some(child) = self.child.as_mut() else {
            return Ok(None);
        };
        if self.exited.is_none()
            && let Some(tree) = &self.tree
            && containment::Containment::exited(tree, child)
                .map_err(|error| format!("Could not inspect tool: {error}"))?
        {
            self.exited = Some(Instant::now());
        }
        // Containment is a last resort for an unresponsive external player.
        if self.exited.is_none()
            && self
                .stop_requested
                .is_some_and(|at| at.elapsed() >= Duration::from_secs(10))
        {
            self.terminate()?;
        }
        let readers_done = self
            .readers
            .iter()
            .all(std::thread::JoinHandle::is_finished);
        if self
            .exited
            .is_some_and(|exited| readers_done || exited.elapsed() >= OUTPUT_DRAIN_GRACE)
        {
            self.terminate()?;
        }
        if !readers_done
            && self
                .terminated
                .is_some_and(|terminated| terminated.elapsed() >= OUTPUT_DRAIN_GRACE)
        {
            if let Ok(mut capture) = self.capture.lock() {
                capture.diagnostic(b"Tool output forcibly closed after bounded drain; captured diagnostics may be incomplete");
            }
            self.reader_stop.store(true, Ordering::Release);
        }
        if self.exited.is_some() && readers_done {
            // Signal the still-anchored group even when pipes already closed:
            // descendants which redirected their output are owned too.
            self.terminate()?;
            let status = self
                .child
                .as_mut()
                .ok_or("Tool ownership lost")?
                .wait()
                .map_err(|error| format!("Could not reap tool: {error}"))?;
            drop(self.child.take());
            self.tree = None;
            for reader in self.readers.drain(..) {
                reader
                    .join()
                    .map_err(|_panic| "Tool output reader panicked".to_string())?;
            }
            Ok(Some(status))
        } else {
            Ok(None)
        }
    }
}

impl Drop for CapturedChild {
    fn drop(&mut self) {
        // Shutdown cannot leave a player writing into this editor's private
        // profile. Read ends are interruptible even if descendants inherited a pipe.
        self.stop();
        if let Some(mut child) = self.child.take() {
            let _killed = child.kill();
            let _reaped = child.wait();
        }
        self.reader_stop.store(true, Ordering::Release);
        for reader in self.readers.drain(..) {
            let _joined = reader.join();
        }
    }
}

fn read_stream(mut stream: impl Read, capture: &Mutex<Capture>) {
    let mut buffer = [0_u8; 8192];
    let mut line = Vec::new();
    loop {
        let count = match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => {
                if let Ok(mut state) = capture.lock() {
                    state.diagnostic(format!("Could not read tool output: {error}").as_bytes());
                }
                break;
            }
        };
        for byte in buffer.get(..count).unwrap_or_default() {
            if *byte == b'\n' {
                if let Ok(mut state) = capture.lock() {
                    state.diagnostic(&line);
                }
                line.clear();
            } else if line.len() < DIAGNOSTIC_BYTES {
                line.push(*byte);
            }
        }
    }
    if !line.is_empty()
        && let Ok(mut state) = capture.lock()
    {
        state.diagnostic(&line);
    }
}
