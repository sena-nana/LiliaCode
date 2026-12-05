use std::path::PathBuf;
use std::sync::Arc;

use nana_ui_platform::{
    HostServiceError, SharedClipboardHost, read_shared_clipboard_transfer, write_shared_clipboard,
};

pub enum ClipboardAttachments {
    Png(Arc<[u8]>),
    Files(Vec<PathBuf>),
}

#[cfg(not(test))]
pub fn host() -> SharedClipboardHost {
    static HOST: std::sync::OnceLock<SharedClipboardHost> = std::sync::OnceLock::new();
    HOST.get_or_init(nana_ui::native_shared_clipboard).clone()
}

#[cfg(test)]
pub fn host() -> SharedClipboardHost {
    thread_local! {
        static HOST: SharedClipboardHost =
            nana_ui_platform::shared_clipboard(nana_ui_platform::MemoryClipboard::new());
    }
    HOST.with(Clone::clone)
}

pub fn write_text(text: &str) -> Result<(), HostServiceError> {
    write_shared_clipboard(&host(), text)
}

pub fn read_attachments(host: &SharedClipboardHost) -> Option<ClipboardAttachments> {
    let transfer = read_shared_clipboard_transfer(host).ok().flatten()?;
    if let Ok(Some(png)) = transfer.read_png() {
        return Some(ClipboardAttachments::Png(png));
    }
    match transfer.read_file_paths() {
        Ok(Some(paths)) if !paths.is_empty() => Some(ClipboardAttachments::Files(paths)),
        _ => None,
    }
}
