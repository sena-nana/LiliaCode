use lilia_harness::LiliaMode;
use nana_ui::runtime::{
    ActionDescriptor, ActionId, ActionRegistry, CONTEXT_MODAL, CONTEXT_SURFACE_INPUT,
    CapturedStroke, ContextPredicate, KeyBinding, KeyModifiers, Keymap,
};

use crate::store::WorkbenchTab;

pub const ACTION_MODE_STANDARD: &str = "mode.standard";
pub const ACTION_MODE_CODE: &str = "mode.code";
pub const ACTION_MODE_MINIMAL: &str = "mode.minimal";
pub const ACTION_MODE_CREATOR: &str = "mode.creator";
pub const ACTION_NEW_CONVERSATION: &str = "task.new";
pub const ACTION_OPEN_PROJECT: &str = "project.open";
pub const ACTION_TOGGLE_SIDEBAR: &str = "view.toggle_sidebar";
pub const ACTION_TOGGLE_INSPECTOR: &str = "view.toggle_inspector";
pub const ACTION_TOGGLE_TERMINAL: &str = "view.toggle_terminal";
pub const ACTION_TOGGLE_THEME: &str = "view.toggle_theme";
pub const ACTION_STOP_GENERATION: &str = "task.stop";
pub const ACTION_TOGGLE_PLAN_MODE: &str = "task.plan_mode";
pub const ACTION_CYCLE_EXECUTION: &str = "task.cycle_execution";
pub const ACTION_RESET_LAYOUT: &str = "view.reset_layout";
pub const ACTION_FORK_SESSION: &str = "task.fork";
pub const ACTION_COMPACT_SESSION: &str = "task.compact";
pub const ACTION_FIND_IN_CONVERSATION: &str = "conversation.find";
pub const ACTION_TAB_CONVERSATION: &str = "tab.conversation";
pub const ACTION_TAB_DIFF: &str = "tab.diff";
pub const ACTION_TAB_FILES: &str = "tab.files";
pub const ACTION_TAB_TERMINAL: &str = "tab.terminal";
pub const ACTION_TAB_SUBAGENTS: &str = "tab.subagents";
pub const ACTION_TAB_BROWSER: &str = "tab.browser";
pub const ACTION_TAB_SETTINGS: &str = "tab.settings";
pub const ACTION_REFRESH_DIFF: &str = "diff.refresh";
pub const ACTION_REFRESH_FILES: &str = "files.refresh";
pub const ACTION_REFRESH_RUNTIME: &str = "runtime.refresh";

pub fn action_id_for_mode(mode: LiliaMode) -> &'static str {
    match mode {
        LiliaMode::Standard => ACTION_MODE_STANDARD,
        LiliaMode::Code => ACTION_MODE_CODE,
        LiliaMode::Minimal => ACTION_MODE_MINIMAL,
        LiliaMode::Creator => ACTION_MODE_CREATOR,
    }
}

pub fn mode_for_action_id(action: &ActionId) -> Option<LiliaMode> {
    match action.as_str() {
        ACTION_MODE_STANDARD => Some(LiliaMode::Standard),
        ACTION_MODE_CODE => Some(LiliaMode::Code),
        ACTION_MODE_MINIMAL => Some(LiliaMode::Minimal),
        ACTION_MODE_CREATOR => Some(LiliaMode::Creator),
        _ => None,
    }
}

pub fn action_id_for_tab(tab: WorkbenchTab) -> &'static str {
    match tab {
        WorkbenchTab::Conversation => ACTION_TAB_CONVERSATION,
        WorkbenchTab::Diff => ACTION_TAB_DIFF,
        WorkbenchTab::Files => ACTION_TAB_FILES,
        WorkbenchTab::Terminal => ACTION_TAB_TERMINAL,
        WorkbenchTab::Subagents => ACTION_TAB_SUBAGENTS,
        WorkbenchTab::Browser => ACTION_TAB_BROWSER,
        WorkbenchTab::Settings => ACTION_TAB_SETTINGS,
        WorkbenchTab::PluginPanel | WorkbenchTab::Tasks => "",
    }
}

pub fn tab_for_action_id(action: &ActionId) -> Option<WorkbenchTab> {
    match action.as_str() {
        ACTION_TAB_CONVERSATION => Some(WorkbenchTab::Conversation),
        ACTION_TAB_DIFF => Some(WorkbenchTab::Diff),
        ACTION_TAB_FILES => Some(WorkbenchTab::Files),
        ACTION_TAB_TERMINAL => Some(WorkbenchTab::Terminal),
        ACTION_TAB_SUBAGENTS => Some(WorkbenchTab::Subagents),
        ACTION_TAB_BROWSER => Some(WorkbenchTab::Browser),
        ACTION_TAB_SETTINGS => Some(WorkbenchTab::Settings),
        _ => None,
    }
}

/// Right-side panels in the order the titlebar lists them, `Ctrl+1` first.
pub const PANEL_TABS: [WorkbenchTab; 5] = [
    WorkbenchTab::Diff,
    WorkbenchTab::Files,
    WorkbenchTab::Terminal,
    WorkbenchTab::Subagents,
    WorkbenchTab::Browser,
];

fn action_key_bindings() -> Vec<KeyBinding> {
    let primary = |key: &str| CapturedStroke::new(key, KeyModifiers::primary());
    let mut bindings = vec![
        KeyBinding::new(ACTION_NEW_CONVERSATION, primary("n")),
        KeyBinding::new(ACTION_OPEN_PROJECT, primary("o")),
        KeyBinding::new(ACTION_FIND_IN_CONVERSATION, primary("f")),
        KeyBinding::new(
            ACTION_CYCLE_EXECUTION,
            CapturedStroke::new(
                "Tab",
                KeyModifiers {
                    shift: true,
                    ..KeyModifiers::empty()
                },
            ),
        ),
        KeyBinding::new(ACTION_TOGGLE_SIDEBAR, primary("b")),
        KeyBinding::new(ACTION_TOGGLE_INSPECTOR, primary("\\")),
        KeyBinding::new(ACTION_TOGGLE_TERMINAL, primary("j")),
    ];
    for (index, tab) in PANEL_TABS.into_iter().enumerate() {
        bindings.push(KeyBinding::new(
            action_id_for_tab(tab),
            primary(&(index + 1).to_string()),
        ));
    }
    bindings.push(KeyBinding::new(ACTION_TAB_SETTINGS, primary(",")));
    bindings.push(KeyBinding::new(
        ACTION_STOP_GENERATION,
        CapturedStroke::new("Escape", KeyModifiers::empty()),
    ));
    bindings
}

pub fn build_action_keymap() -> Keymap {
    Keymap::new(action_key_bindings())
}

/// `label` followed by the shortcut bound to `action`, for tooltips.
pub fn label_with_shortcut(label: &str, action: &str) -> String {
    action_key_bindings()
        .iter()
        .find(|binding| binding.action.as_str() == action)
        .map_or_else(
            || label.to_owned(),
            |binding| format!("{label} ({})", binding.display()),
        )
}

/// Rows of the shortcut list in settings: every bound action, then the keys that belong to
/// one control or one moment and so have no action of their own.
pub fn shortcut_reference() -> Vec<(String, String)> {
    let primary = |key: &str| CapturedStroke::new(key, KeyModifiers::primary()).display();
    let primary_shift = |key: &str| {
        CapturedStroke::new(
            key,
            KeyModifiers {
                shift: true,
                ..KeyModifiers::primary()
            },
        )
        .display()
    };
    let registry = build_action_registry();
    let mut rows = vec![(
        String::from("打开命令 / 文件快速跳转面板"),
        [primary("k"), primary("p"), primary_shift("p")].join(" / "),
    )];
    rows.extend(
        action_key_bindings()
            .iter()
            .filter(|binding| binding.action.as_str() != ACTION_STOP_GENERATION)
            .filter_map(|binding| {
                let action = registry.get(&binding.action)?;
                Some((action.label.clone(), binding.display()))
            }),
    );
    rows.extend([
        (String::from("保存当前编辑的文件"), primary("s")),
        (
            String::from("终端复制 / 粘贴"),
            [primary_shift("c"), primary_shift("v")].join(" / "),
        ),
        (String::from("粘贴剪贴板图片附件"), primary("v")),
        (
            String::from("发送消息 / 换行"),
            String::from("Enter / Shift+Enter"),
        ),
        (String::from("批准待确认审批或提交交互"), primary("Enter")),
        (
            String::from("关闭浮层 / 退出设置 / 拒绝待确认 / 停止生成"),
            String::from("Escape"),
        ),
    ]);
    rows
}

fn tab_label_zh(tab: WorkbenchTab) -> &'static str {
    match tab {
        WorkbenchTab::Conversation => "对话工作区",
        WorkbenchTab::Diff => "代码变更",
        WorkbenchTab::Files => "工作区文件",
        WorkbenchTab::Terminal => "终端",
        WorkbenchTab::Subagents => "子代理与轨迹",
        WorkbenchTab::Browser => "浏览器",
        WorkbenchTab::PluginPanel => "扩展面板",
        WorkbenchTab::Tasks => "任务",
        WorkbenchTab::Settings => "设置",
    }
}

fn mode_label_zh(mode: LiliaMode) -> &'static str {
    match mode {
        LiliaMode::Standard => "标准",
        LiliaMode::Code => "代码",
        LiliaMode::Minimal => "精简",
        LiliaMode::Creator => "创造者",
    }
}

pub fn build_action_registry() -> ActionRegistry {
    let mut registry = ActionRegistry::new();
    registry
        .register(
            ActionDescriptor::labeled(ACTION_NEW_CONVERSATION, "新建会话")
                .category("会话")
                .keywords(["task", "new", "chat", "新建", "对话"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique task action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_OPEN_PROJECT, "打开本地项目")
                .category("工作区")
                .keywords(["project", "folder", "open", "workspace", "打开", "项目"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique project open action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_TOGGLE_SIDEBAR, "切换左侧会话栏")
                .category("视图")
                .keywords(["sidebar", "toggle", "panel", "侧边栏"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique sidebar toggle action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_TOGGLE_INSPECTOR, "切换右侧工作台")
                .category("视图")
                .keywords(["inspector", "right", "workbench", "右侧", "工作台"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique inspector toggle action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_TOGGLE_TERMINAL, "切换终端面板")
                .category("视图")
                .keywords(["terminal", "shell", "pty", "终端"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique terminal toggle action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_TOGGLE_THEME, "切换浅色/深色外观")
                .category("外观")
                .keywords([
                    "theme",
                    "dark",
                    "light",
                    "appearance",
                    "主题",
                    "深色",
                    "浅色",
                ])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique theme toggle action id");
    for mode in LiliaMode::ALL {
        registry
            .register(
                ActionDescriptor::labeled(
                    action_id_for_mode(mode),
                    format!("切换模式：{}", mode_label_zh(mode)),
                )
                .category("模式")
                .keywords(["mode", mode.as_str(), mode.label(), "模式"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
            )
            .expect("unique mode action id");
    }
    for tab in WorkbenchTab::ALL {
        registry
            .register(
                ActionDescriptor::labeled(
                    action_id_for_tab(tab),
                    format!("打开视图：{}", tab_label_zh(tab)),
                )
                .category("导航")
                .keywords(["tab", tab.as_str(), tab.label(), tab_label_zh(tab)])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
            )
            .expect("unique tab action id");
    }
    registry
        .register(
            ActionDescriptor::labeled(ACTION_REFRESH_DIFF, "刷新代码变更")
                .category("工作区")
                .keywords(["git", "diff", "refresh", "刷新", "变更"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique diff refresh action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_REFRESH_FILES, "刷新工作区文件")
                .category("工作区")
                .keywords(["files", "refresh", "workspace", "文件", "刷新"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique files refresh action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_REFRESH_RUNTIME, "刷新运行与扩展状态")
                .category("扩展")
                .keywords(["plugins", "runtime", "refresh", "扩展", "刷新"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique runtime refresh action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_STOP_GENERATION, "停止当前生成")
                .category("会话")
                .keywords(["stop", "cancel", "abort", "停止"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique stop action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_TOGGLE_PLAN_MODE, "切换计划模式")
                .category("会话")
                .keywords(["plan", "readonly", "计划", "规划"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique plan mode action id");
    registry
        .register(
            ActionDescriptor::labeled(
                ACTION_CYCLE_EXECUTION,
                "切换执行模式（默认询问 / 自动编辑 / 计划）",
            )
            .category("会话")
            .keywords(["permission", "ask", "plan", "权限", "计划", "执行"])
            // A focused terminal or page keeps Shift+Tab for itself.
            .when(ContextPredicate::always().none_of([CONTEXT_MODAL, CONTEXT_SURFACE_INPUT])),
        )
        .expect("unique execution mode action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_RESET_LAYOUT, "重置面板布局")
                .category("视图")
                .keywords(["layout", "reset", "dock", "布局", "重置", "面板"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique layout reset action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_FORK_SESSION, "分叉当前会话")
                .category("会话")
                .keywords(["fork", "branch", "分叉", "分支"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique fork action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_COMPACT_SESSION, "压缩会话上下文")
                .category("会话")
                .keywords(["compact", "summarize", "context", "压缩", "上下文"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique compact action id");
    registry
        .register(
            ActionDescriptor::labeled(ACTION_FIND_IN_CONVERSATION, "在当前对话中查找")
                .category("会话")
                .keywords(["find", "search", "conversation", "查找", "搜索"])
                .when(ContextPredicate::always().none_of([CONTEXT_MODAL])),
        )
        .expect("unique conversation find action id");
    registry
}
