#![forbid(unsafe_code)]

pub mod api;
pub mod archive;
pub mod audit;
pub mod auth;
pub mod blobs;
pub mod config;
pub mod db;
pub mod error;
pub mod events;
pub mod healthcheck;
pub mod integrity;
pub mod locations;
pub mod maintenance;
pub mod mdns;
pub mod metrics;
pub mod mounts;
pub mod notify;
pub mod ratelimit;
pub mod repo;
pub mod retention;
pub mod server;
pub mod state;
pub mod tls;
pub mod trash;
pub mod uploads;

pub use config::Config;
pub use server::{RunningServer, StartError, start};
