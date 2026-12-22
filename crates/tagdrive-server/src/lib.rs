//! `tagdrive-server` library: HTTP application, configuration and the drive service layer.

pub mod admin;
pub mod api;
pub mod app;
pub mod auth;
// Foundation APIs (config accessors, error constructors, notify registry) are consumed by later milestones.
#[allow(dead_code)]
pub mod config;
#[allow(dead_code)]
pub mod error;
pub mod service;
#[allow(dead_code)]
pub mod state;
pub mod telemetry;
