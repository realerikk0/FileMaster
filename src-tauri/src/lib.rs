pub mod files;
pub mod identity;
pub mod model;
pub mod network;
pub mod pairing;
pub mod receiver;
pub mod remote;
pub mod sender;
pub mod service;
pub mod storage;

#[cfg(feature = "desktop")]
pub mod desktop;

#[cfg(feature = "desktop")]
pub mod media;
#[cfg(feature = "desktop")]
pub mod screenshot;

#[cfg(feature = "desktop")]
mod desktop_notifications;

pub mod automation;
pub mod mcp;
