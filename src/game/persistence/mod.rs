//! Durable campaign receipts and checkpoints share the same ordered writer.
pub(super) mod campaign;
pub(super) mod checkpoint;
mod save;

pub(super) use save::WriteOutcome;
