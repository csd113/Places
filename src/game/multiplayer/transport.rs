//! Bounded, versioned frames for one local TCP session.

use super::horde::{Intent, Scene};
use super::play::Pose;
use super::protocol::{Invitation, map_display_name};
use super::scene::LevelScene;
use super::shared_world::WorldPacket;
use super::wave::Wave;
use crate::engine::package::archive::MAX_PROJECT_TRANSPORT_BYTES;
use serde::{Deserialize, Serialize};
use std::io::{self, Read as _, Write as _};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub(super) const VERSION: u16 = 8;
pub(super) const CHUNK_BYTES: usize = 64 * 1024;
const CONTROL_BYTES: usize = 4096;
// A full scene can contain both the maximum rendered actor count and every
// physical slot, including long actor identifiers and round-trip float text.
const BULK_BYTES: usize = 96 * 1024;
const LEVEL_SCENE_BYTES: usize = 256 * 1024;
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(150);
#[cfg(windows)]
const WRITE_RETRY: Duration = Duration::from_millis(2);
const CONTROL: u8 = 1;
const DATA: u8 = 2;
const BULK: u8 = 3;
const LEVEL_SCENE: u8 = 4;

#[derive(Clone, Debug, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::game) struct PackageOffer {
    pub(in crate::game) title: String,
    pub(super) member: String,
    pub(in crate::game) bytes: u64,
    pub(super) digest: [u8; 32],
}

impl PackageOffer {
    pub(super) fn validate(&mut self) -> Result<(), String> {
        if self.bytes == 0 || self.bytes > MAX_PROJECT_TRANSPORT_BYTES {
            return Err("The host offered a package outside Places' size limit".into());
        }
        if !valid_member(&self.member) {
            return Err("The host offered an invalid level identifier".into());
        }
        self.title = map_display_name(&self.title);
        Ok(())
    }
}

pub(super) fn valid_member(member: &str) -> bool {
    !member.trim().is_empty() && member.len() <= 128 && !member.chars().any(char::is_control)
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Control {
    Hello {
        version: u16,
        invitation: Invitation,
        name: String,
        preferred_colour: String,
    },
    Offer {
        version: u16,
        package: PackageOffer,
    },
    InvitationExpired,
    PackageUnavailable,
    Download,
    DownloadFinished,
    Preparing,
    Ready {
        digest: [u8; 32],
        member: String,
    },
    Joined {
        name: String,
        host_colour: String,
        guest_colour: String,
    },
    Play {
        event: PlayMessage,
    },
    Ping,
    Pong,
    Leave,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum PlayMessage {
    Pose {
        pose: Pose,
        stamp: u64,
        reset: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wave: Option<Wave>,
    },
    Chat {
        message: String,
    },
    Travel {
        member: String,
        regroup: bool,
    },
    Arrived {
        member: String,
    },
    Regroup,
    RegroupTo {
        member: Option<String>,
    },
    RegroupDeclined,
    World {
        packet: WorldPacket,
    },
    Horde {
        epoch: u32,
        scene: Box<Scene>,
    },
    Scene {
        epoch: u32,
        host_epoch: u32,
        scene: Box<LevelScene>,
    },
    HordeIntent {
        epoch: u32,
        intent: Intent,
    },
}

pub(super) struct Connection<'a> {
    stream: TcpStream,
    cancelled: &'a AtomicBool,
}

impl<'a> Connection<'a> {
    pub(super) fn new(stream: TcpStream, cancelled: &'a AtomicBool) -> io::Result<Self> {
        stream.set_nonblocking(false)?;
        stream.set_ttl(1)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(POLL))?;
        #[cfg(not(windows))]
        stream.set_write_timeout(Some(POLL))?;
        Ok(Self { stream, cancelled })
    }

    pub(super) fn send(&mut self, control: &Control) -> Result<(), String> {
        let bytes = serde_json::to_vec(control).map_err(|error| error.to_string())?;
        self.send_frame(CONTROL, &bytes)
    }

    pub(super) fn use_gameplay_poll(&self) -> Result<(), String> {
        self.stream
            .set_read_timeout(Some(Duration::from_millis(16)))
            .map_err(|error| error.to_string())
    }

    pub(super) fn play(&mut self, event: PlayMessage) -> Result<(), String> {
        if matches!(
            event,
            PlayMessage::Scene {
                scene: _,
                epoch: _,
                host_epoch: _
            }
        ) {
            let mut control = Control::Play { event };
            let mut bytes = serde_json::to_vec(&control).map_err(|error| error.to_string())?;
            if bytes.len() > BULK_BYTES
                && let Control::Play {
                    event:
                        PlayMessage::Scene {
                            scene,
                            epoch: _,
                            host_epoch: _,
                        },
                } = &mut control
            {
                // A crowded level should keep its actor list and clip progress
                // rather than disconnect just because joint overrides don't fit.
                scene.omit_joint_overrides();
                bytes = serde_json::to_vec(&control).map_err(|error| error.to_string())?;
            }
            self.send_frame(LEVEL_SCENE, &bytes)
        } else if matches!(event, PlayMessage::Horde { scene: _, epoch: _ }) {
            let bytes =
                serde_json::to_vec(&Control::Play { event }).map_err(|error| error.to_string())?;
            self.send_frame(BULK, &bytes)
        } else {
            self.send(&Control::Play { event })
        }
    }

    pub(super) fn send_data(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.send_frame(DATA, bytes)
    }

    fn send_frame(&mut self, kind: u8, bytes: &[u8]) -> Result<(), String> {
        let size = u32::try_from(bytes.len()).map_err(|error| error.to_string())?;
        if !is_frame_length_valid(kind, size) {
            return Err("Invalid outgoing multiplayer frame length".into());
        }
        #[cfg(not(windows))]
        {
            self.write_frame(kind, size, bytes)
        }
        #[cfg(windows)]
        {
            // Winsock leaves the stream in an indeterminate state after a blocking
            // send times out. Retrying the same bytes can duplicate part of a frame.
            // This worker owns both directions, so switch modes only while writing.
            self.stream
                .set_nonblocking(true)
                .map_err(|error| error.to_string())?;
            let result = self.write_frame(kind, size, bytes);
            result.and(
                self.stream
                    .set_nonblocking(false)
                    .map_err(|error| error.to_string()),
            )
        }
    }

    fn write_frame(&mut self, kind: u8, size: u32, bytes: &[u8]) -> Result<(), String> {
        let started = Instant::now();
        self.write(&[kind], started)?;
        self.write(&size.to_be_bytes(), started)?;
        self.write(bytes, started)
    }

    pub(super) fn poll_control(&mut self) -> Result<Option<Control>, String> {
        self.poll_message(false)
    }

    pub(super) fn poll_play(&mut self) -> Result<Option<Control>, String> {
        self.poll_message(true)
    }

    fn poll_message(&mut self, active: bool) -> Result<Option<Control>, String> {
        let Some((kind, len, started)) = self.read_header()? else {
            return Ok(None);
        };
        if kind != CONTROL && !(active && matches!(kind, BULK | LEVEL_SCENE)) {
            return Err("Unexpected data in the multiplayer conversation".into());
        }
        let mut bytes = vec![0; len];
        self.read_body(&mut bytes, started)?;
        let message = serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid multiplayer message: {error}"))?;
        let is_horde = matches!(
            message,
            Control::Play {
                event: PlayMessage::Horde { epoch: _, scene: _ }
            }
        );
        let is_scene = matches!(
            message,
            Control::Play {
                event: PlayMessage::Scene {
                    epoch: _,
                    host_epoch: _,
                    scene: _
                }
            }
        );
        if (kind == BULK) != is_horde || (kind == LEVEL_SCENE) != is_scene {
            return Err("Invalid bulk scene frame type".into());
        }
        Ok(Some(message))
    }

    pub(super) fn wait_control(&mut self, time: Duration) -> Result<Control, String> {
        let started = Instant::now();
        while started.elapsed() < time {
            if let Some(message) = self.poll_control()? {
                return Ok(message);
            }
        }
        Err("The other player did not respond in time".into())
    }

    pub(super) fn receive_data<'b>(
        &mut self,
        buffer: &'b mut [u8],
        remaining: u64,
    ) -> Result<&'b [u8], String> {
        let start = Instant::now();
        while start.elapsed() < FRAME_TIMEOUT {
            let Some((kind, len, received)) = self.read_header()? else {
                continue;
            };
            if kind != DATA || u64::try_from(len).map_or(true, |size| size > remaining) {
                return Err("The host sent data outside the agreed package length".into());
            }
            let portion = buffer
                .get_mut(..len)
                .ok_or("Map data exceeds the receive buffer")?;
            self.read_body(portion, received)?;
            return Ok(portion);
        }
        Err("The map download stopped responding".into())
    }

    fn read_header(&mut self) -> Result<Option<(u8, usize, Instant)>, String> {
        check_io(self.cancelled, Instant::now())?;
        let mut kind = [0];
        match self.stream.read(&mut kind) {
            Ok(0) => return Err("The other player closed the connection".into()),
            Ok(_) => {}
            Err(error) if retryable(&error) => return Ok(None),
            Err(error) => return Err(error.to_string()),
        }
        let started = Instant::now();
        let mut length = [0; 4];
        self.read_body(&mut length, started)?;
        let [frame_kind] = kind;
        let size = u32::from_be_bytes(length);
        if !is_frame_length_valid(frame_kind, size) {
            return Err("Invalid multiplayer frame type or size".into());
        }
        Ok(Some((
            frame_kind,
            usize::try_from(size).map_err(|error| error.to_string())?,
            started,
        )))
    }

    fn read_body(&mut self, mut buffer: &mut [u8], started: Instant) -> Result<(), String> {
        while !buffer.is_empty() {
            check_io(self.cancelled, started)?;
            match self.stream.read(buffer) {
                Ok(0) => return Err("The other player closed the connection".into()),
                Ok(read) => {
                    buffer = buffer
                        .get_mut(read..)
                        .ok_or("Multiplayer read exceeds the buffer")?;
                }
                Err(error) if retryable(&error) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(())
    }

    fn write(&mut self, mut buffer: &[u8], started: Instant) -> Result<(), String> {
        while !buffer.is_empty() {
            check_io(self.cancelled, started)?;
            match self.stream.write(buffer) {
                Ok(0) => return Err("The other player closed the connection".into()),
                Ok(written) => {
                    buffer = buffer
                        .get(written..)
                        .ok_or("Multiplayer write exceeds the buffer")?;
                }
                #[cfg(windows)]
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(WRITE_RETRY);
                }
                Err(error)
                    if retryable(&error)
                        && !(cfg!(windows) && error.kind() == io::ErrorKind::TimedOut) => {}
                Err(error) => return Err(error.to_string()),
            }
        }
        Ok(())
    }
}

pub(super) fn is_frame_length_valid(kind: u8, size: u32) -> bool {
    let limit = match kind {
        CONTROL => CONTROL_BYTES,
        DATA => CHUNK_BYTES,
        BULK => BULK_BYTES,
        LEVEL_SCENE => LEVEL_SCENE_BYTES,
        _ => return false,
    };
    size > 0 && usize::try_from(size).is_ok_and(|length| length <= limit)
}

fn check_io(cancelled: &AtomicBool, started: Instant) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        return Err("Local multiplayer cancelled".into());
    }
    if started.elapsed() >= FRAME_TIMEOUT {
        return Err("The multiplayer connection stopped responding".into());
    }
    Ok(())
}

fn retryable(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::Interrupted | io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}
