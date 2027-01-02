//! Remote host support: the protocol, the hub that tracks hosts, and the
//! client that runs on a Mac.

pub mod client;
pub mod hub;
#[cfg(test)]
mod join_test;
pub mod protocol;
pub mod remote;
#[cfg(test)]
pub(crate) mod remote_test;

pub use hub::Hub;
pub use remote::RemoteSite;
