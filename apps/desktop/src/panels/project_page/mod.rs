//! The tasks of a project: a list by status and, beside it, the task being looked at.

mod dependencies;
mod detail;
mod list;
mod new_task;

pub use dependencies::build_start_early_dialog;
pub use new_task::build_new_task_dialog;

use lilia_contracts::ProductTaskStatus;
use nana_ui::Icon;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{IntoView, Store, StorePath, signal, when, widget};
use nana_ui::runtime::{
    IconGlyph, LengthSpec, SemanticColorRole, SizeChanged, Stack, View, ViewContext,
};

use crate::messages::DesktopMessage;
use crate::panels::left_rail::format_relative_time_compact;
use crate::store::{
    ConversationAttention, ConversationRow, ProjectPageStoreStoreFields, ShellStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, conversation_attention,
};
use crate::target_ids::{self, bind_target};

const DETAIL_WIDTH_PX: f32 = 372.0;
/// Below this the detail takes the place of the list.
const SIDE_BY_SIDE_MIN_WIDTH_PX: f32 = 760.0;
const STATUS_ICON_PX: f32 = 14.0;

fn send<V: View>(cx: &mut ViewContext<'_, V>, message: impl Into<DesktopMessage>) {
    cx.dispatch_program_all(message.into());
}

pub fn build_project_page(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let narrow = signal(false);
    let has_detail = move || !page.selected().with(String::is_empty);
    bind_target(
        widget(
            Stack::row(0.0)
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.height = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(0.0));
                    layout.flex_grow = Some(1.0);
                })
                .surface(SemanticColorRole::Background),
        )
        .on(move |size: &SizeChanged| {
            let is_narrow = size.width < SIDE_BY_SIDE_MIN_WIDTH_PX;
            if narrow.get_untracked() != is_narrow {
                narrow.set(is_narrow);
            }
        }),
        target_ids::TASKS_PAGE,
    )
    .children((
        when(
            move || !(narrow.get() && has_detail()),
            move || list::build_list(store),
        ),
        when(has_detail, move || detail::build_detail(store, narrow)),
    ))
}

fn status_icon(status: ProductTaskStatus) -> (Icon, SemanticColorRole) {
    match status {
        ProductTaskStatus::Todo => (tabler::CIRCLE_DASHED, SemanticColorRole::Muted),
        ProductTaskStatus::InProgress => (tabler::CIRCLE_HALF_2, SemanticColorRole::Accent),
        ProductTaskStatus::Blocked => (tabler::CIRCLE_MINUS, SemanticColorRole::Warning),
        ProductTaskStatus::Done => (tabler::CIRCLE_CHECK, SemanticColorRole::Success),
        ProductTaskStatus::Cancelled => (tabler::CIRCLE_X, SemanticColorRole::Muted),
    }
}

fn status_glyph(status: ProductTaskStatus) -> impl IntoView {
    let (icon, role) = status_icon(status);
    widget(
        IconGlyph::new(icon)
            .size(STATUS_ICON_PX)
            .role(role)
            .decorative(),
    )
}

fn relative_time(at_ms: i64) -> String {
    const DAY_MS: i64 = 86_400_000;
    let now = now_ms();
    if (DAY_MS..2 * DAY_MS).contains(&(now - at_ms)) {
        return String::from("昨天");
    }
    format_relative_time_compact(at_ms, now)
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// The conversations of a task, the most recent first.
fn conversations_of(store: Store<WorkbenchStore>, task_id: &str) -> Vec<ConversationRow> {
    let links = store.project_page().conversation_tasks().get();
    let mut rows: Vec<ConversationRow> = store.shell().conversations().with(|rows| {
        rows.iter()
            .filter(|row| links.get(&row.id).is_some_and(|task| task == task_id))
            .cloned()
            .collect()
    });
    rows.sort_by_key(|row| std::cmp::Reverse(row.updated_at_ms));
    rows
}

fn attention_of(store: Store<WorkbenchStore>, row: &ConversationRow) -> ConversationAttention {
    conversation_attention(store, &row.id, row.run_state)
}
