use lilia_harness::{
    BrowserControl, BrowserHostRequest, BrowserHostRequestKind, BrowserState, redact_url,
};
use nana_ui::runtime::view::Store;

use crate::pictures::{Image, Picture};

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserConsoleRow {
    pub level: String,
    pub text: String,
    pub url: String,
    pub line: Option<u32>,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserNetworkRow {
    pub request_id: String,
    pub method: String,
    pub url: String,
    pub status: Option<u16>,
    pub mime_type: String,
    pub failed: bool,
    pub error_text: String,
    pub request_headers: Vec<(String, String)>,
    pub response_headers: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserTargetRow {
    pub id: String,
    pub role: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserTabRow {
    pub key: String,
    pub project_id: String,
    pub conversation_id: String,
    pub tab_id: String,
    pub control_label: String,
    pub is_human_control: bool,
    pub title: String,
    pub safe_url: String,
    pub lifecycle: u64,
    pub page_version: u64,
    pub target_count: usize,
    pub targets: Vec<BrowserTargetRow>,
    pub screenshot_artifact: String,
}

impl BrowserTabRow {
    pub fn from_state(state: &BrowserState) -> Self {
        let project_id = state.scope.project_id.as_str().to_owned();
        let conversation_id = state.scope.conversation_id.as_str().to_owned();
        let tab_id = state.scope.tab_id.clone();
        let (control_label, is_human_control) = match state.control {
            BrowserControl::Agent => (String::from("代理控制"), false),
            BrowserControl::Human => (String::from("人工接管"), true),
        };
        let title = if state.page.title.trim().is_empty() {
            tab_id.clone()
        } else {
            state.page.title.clone()
        };
        let safe_url = redact_url(&state.page.url);
        let targets: Vec<BrowserTargetRow> = state
            .page
            .targets
            .iter()
            .take(16)
            .map(|target| {
                let label = if target.name.trim().is_empty() {
                    target.id.clone()
                } else {
                    target.name.clone()
                };
                BrowserTargetRow {
                    id: target.id.clone(),
                    role: target.role.clone(),
                    label,
                }
            })
            .collect();
        Self {
            key: format!("{project_id}:{conversation_id}:{tab_id}"),
            project_id,
            conversation_id,
            tab_id,
            control_label,
            is_human_control,
            title,
            safe_url,
            lifecycle: state.lifecycle,
            page_version: state.page_version,
            target_count: state.page.targets.len(),
            targets,
            screenshot_artifact: state.page.screenshot_artifact.clone().unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserHostRequestRow {
    pub id: u64,
    pub scope_label: String,
    pub kind_label: String,
    pub detail: String,
    pub lifecycle: u64,
    pub page_version: u64,
}

impl BrowserHostRequestRow {
    pub fn from_request(request: &BrowserHostRequest) -> Self {
        let scope_label = format!(
            "{}:{}:{}",
            request.scope.project_id.as_str(),
            request.scope.conversation_id.as_str(),
            request.scope.tab_id
        );
        let (kind_label, detail) = match &request.kind {
            BrowserHostRequestKind::Download { suggested_filename } => {
                (String::from("下载"), format!("文件: {suggested_filename}"))
            }
            BrowserHostRequestKind::Upload { multiple } => (
                String::from("上传"),
                if *multiple {
                    String::from("请求选择多个文件")
                } else {
                    String::from("请求选择单个文件")
                },
            ),
            BrowserHostRequestKind::NewWindow { url } => (
                String::from("新窗口"),
                format!("目标地址: {}", redact_url(url)),
            ),
        };
        Self {
            id: request.id,
            scope_label,
            kind_label,
            detail,
            lifecycle: request.lifecycle,
            page_version: request.page_version,
        }
    }
}

pub fn browser_tab_rows_from_states(states: &[BrowserState]) -> Vec<BrowserTabRow> {
    states.iter().map(BrowserTabRow::from_state).collect()
}

pub fn browser_host_request_rows_from_requests(
    requests: &[BrowserHostRequest],
) -> Vec<BrowserHostRequestRow> {
    requests
        .iter()
        .map(BrowserHostRequestRow::from_request)
        .collect()
}

/// What the window shows of a browser tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BrowserView {
    pub picture: Picture,
    /// What is drawn on it.
    pub image: Image,
}

#[derive(Clone, Debug, PartialEq, Eq, Store)]
pub struct BrowserStore {
    pub browser_available: bool,
    pub browser_visible_window: bool,
    pub browser_visible_window_busy: bool,
    pub browser_tabs: Vec<BrowserTabRow>,
    pub browser_host_requests: Vec<BrowserHostRequestRow>,
    pub browser_address_input: String,
    pub active_browser_tab_key: String,
    pub browser_page_excerpt: String,
    pub browser_viewport: Option<BrowserView>,
    pub browser_image_preview_open: bool,
    pub browser_click_target: String,
    pub browser_type_target: String,
    pub browser_type_text: String,
    pub browser_allow_localhost: bool,
    pub browser_binary_hint: String,
    pub browser_inspector_subtab: String,
    pub browser_console_input: String,
    pub browser_console_logs: Vec<BrowserConsoleRow>,
    pub browser_network_logs: Vec<BrowserNetworkRow>,
}

impl BrowserStore {
    pub fn initial() -> Self {
        Self {
            browser_available: false,
            browser_visible_window: false,
            browser_visible_window_busy: false,
            browser_tabs: Vec::new(),
            browser_host_requests: Vec::new(),
            browser_address_input: String::from("https://"),
            active_browser_tab_key: String::new(),
            browser_page_excerpt: String::new(),
            browser_viewport: None,
            browser_image_preview_open: false,
            browser_click_target: String::new(),
            browser_type_target: String::new(),
            browser_type_text: String::new(),
            browser_allow_localhost: false,
            browser_binary_hint: String::new(),
            browser_inspector_subtab: String::from("details"),
            browser_console_input: String::new(),
            browser_console_logs: Vec::new(),
            browser_network_logs: Vec::new(),
        }
    }
}
