#![forbid(unsafe_code)]
//! Shared wire protocol, identity, URI config, and TLS SPKI pinning primitives
//! for ShellAX P2P remote control and `shellax-server`.

pub mod cert_pin;
pub mod peer;
pub mod rpc;
pub mod signaling;
pub mod stream;
pub mod uri;
