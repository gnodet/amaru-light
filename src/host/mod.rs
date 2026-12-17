//! Remote host support: the protocol, the hub that tracks hosts, and the
//! client that runs on a Mac.

pub mod client;
pub mod hub;
pub mod protocol;

pub use hub::Hub;
