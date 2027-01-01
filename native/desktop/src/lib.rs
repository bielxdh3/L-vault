mod app;

pub mod dashboard;
pub mod gmail;
pub mod health;
pub mod history;
pub mod maintenance;
pub mod oauth;
pub mod photos;
pub mod protection;
pub mod resilience;
pub mod runner;
mod semantic;
pub mod settings;
pub mod timeline;
pub mod transfer;
mod watch;
mod yaml;

pub use app::{DesktopApp, Screen};
