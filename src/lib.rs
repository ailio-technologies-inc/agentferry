//! agentferry: keep every machine your coding agents run on signed in, as whatever account your main machine uses, peer to
//! peer over Iroh. See DESIGN.md for the design and README.md for use.

pub mod adapter;
pub mod config;
pub mod control;
pub mod credstore;
pub mod daemon;
pub mod net;
pub mod proto;
pub mod pty;
pub mod refresh;
pub mod remote_auth;
pub mod service;
pub mod state;
pub mod ticket;
pub mod update;
pub mod util;

pub use config::Config;
pub use daemon::Daemon;
