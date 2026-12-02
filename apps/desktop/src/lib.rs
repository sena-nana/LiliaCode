pub mod actions;
#[cfg(debug_assertions)]
pub mod agent_debug;
pub mod app;
pub mod composer;
pub mod panels;
pub mod store;
pub mod target_ids;
pub mod terminal_screen;
pub mod timeline;
pub mod view;

pub use app::LiliaDesktopApp;
pub use view::DesktopMessage;

#[cfg(test)]
mod tests;
