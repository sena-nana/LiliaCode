// The store holds textures, and wgpu nests its types deeply.
#![recursion_limit = "256"]

pub mod actions;
#[cfg(debug_assertions)]
pub mod agent_debug;
pub mod app;
pub mod clipboard;
pub mod composer;
pub mod messages;
pub mod panels;
pub mod pictures;
pub mod plugin_results;
pub mod store;
pub mod target_ids;
pub mod theme;
pub mod timeline;
pub mod view;

pub use app::LiliaDesktopApp;
pub use messages::{
    CodingMsg, ConversationMsg, DesktopMessage, PendingConfirmAction, SettingsMsg, ShellMsg,
    TerminalBrowserMsg,
};

#[cfg(test)]
mod tests;
