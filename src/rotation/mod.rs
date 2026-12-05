//! Damage meter and rotation recorder: the hits the player's team lands, added up as they
//! land, and recorded for a damage calculator to make a rotation of.
//!
//! The pieces, in the order a captured frame goes through them:
//!
//! - `frames` repairs the packet stream so the sniffer cannot stall on a lost packet,
//! - the sniffer (unchanged from upstream) decrypts it into commands,
//! - `events` reads the client's combat commands with the field numbers of `profile`: who
//!   hit, for how much, and what the hit named as its source. A recording is these alone,
//! - `meter` names them with `table` and adds them up for the person watching,
//! - `recorder` keeps both, and `ui` shows them.
//!
//! The profile and the table are `data`: built in, and replaced by newer when it is published.

use std::sync::{LazyLock, Mutex, MutexGuard};

pub mod builds;
pub mod data;
mod events;
pub mod frames;
mod meter;
mod profile;
mod recorder;
#[cfg(test)]
mod replay;
mod table;
pub mod ui;
mod wire;

pub use frames::{Conditioner, Direction};
pub use recorder::Recorder;

/// `None` when the embedded profile or hit table cannot be read, which a build that passed its
/// tests does not do.
static RECORDER: LazyLock<Mutex<Option<Recorder>>> = LazyLock::new(|| {
    Mutex::new(match Recorder::new() {
        Ok(recorder) => Some(recorder),
        Err(e) => {
            tracing::error!("damage meter unavailable: {e:#}");
            None
        }
    })
});

/// The recorder the monitor feeds and the window shows.
///
/// A global rather than a value passed from the app to the monitor: it keeps this fork's
/// changes to upstream's files to a few lines, so rebasing onto upstream stays easy.
pub fn recorder() -> MutexGuard<'static, Option<Recorder>> {
    RECORDER
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}
