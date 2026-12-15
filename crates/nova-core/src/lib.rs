//! nova-core: storage (phase 1, design §7 and §5).
#![forbid(unsafe_code)]

pub mod brain {
    pub mod client;
}
pub mod daemon;
pub mod pairing;
pub mod runtime;
pub mod storage;
