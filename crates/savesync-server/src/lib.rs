#![forbid(unsafe_code)]

pub mod api;
pub mod auth;
pub mod blobs;
pub mod config;
pub mod db;
pub mod error;
pub mod healthcheck;
pub mod maintenance;
pub mod mdns;
pub mod mounts;
pub mod ratelimit;
pub mod repo;
pub mod server;
pub mod state;
pub mod tls;

pub use config::Config;
pub use server::{RunningServer, StartError, start};
