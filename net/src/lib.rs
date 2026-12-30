//! Drift connection layer: handshake, switchable encrypted channel, bandwidth
//! upgrade ladder, and the receive loop. Async (tokio), OS-agnostic; platform
//! services come in through [`upgrade::Platform`].

pub mod channel;
pub mod dual;
pub mod handshake;
pub mod health;
pub mod pack;
pub mod receive;
pub mod resume;
pub mod send;
pub mod stats;
pub mod upgrade;

pub use handshake::{Connected, LocalIdentity, PeerInfo, accept};
pub use receive::{Medium, ReceiveConfig, ReceiveEvent};
pub use health::Health;
pub use upgrade::{NoPlatform, Platform, Rung, Timeouts};

/// Compression, as set in Settings (on unless turned off), used from the next share on.
pub mod compress {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

    static ON: AtomicBool = AtomicBool::new(true);

    pub fn set(on: bool) {
        ON.store(on, Relaxed);
    }

    pub fn ours() -> bool {
        ON.load(Relaxed)
    }
}

/// The connection mode picked in Settings (see `drift_core::drift::Mode`), used from the next share on.
pub mod mode {
    use std::sync::RwLock;

    pub use drift_core::drift::Mode;

    static MODE: RwLock<Mode> = RwLock::new(Mode::Direct);

    pub fn set(m: Mode) {
        *MODE.write().unwrap() = m;
    }

    pub fn ours() -> Mode {
        *MODE.read().unwrap()
    }
}
