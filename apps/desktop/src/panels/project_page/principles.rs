//! The design principles of a project, those that are not used any more at the end.

use std::sync::Arc;

use lilia_contracts::AssetUsage;
use nana_ui::runtime::view::{
    IntoView, Store, StorePath, computed, dynamic, each, empty_state, status_badge, when, widget,
};
use nana_ui::runtime::{
    Activate, LengthSpec, ListItem, SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::RadiusTier;

use super::list::{ROW_INSET_PX, group_heading, load_failed, scrolled_groups};
use super::parts::{hint, row};
use crate::messages::ProjectPageMsg;
use crate::panels::{centered_empty_slot, truncating_text};
use crate::store::{
    PrincipleRow, PrinciplesStoreStoreFields, ProjectPageStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, listed_principles, show_principle, usage_label,
};
use crate::target_ids::{self, bind_target};

const ROW_HEIGHT_PX: f32 = 48.0;
const ROW_GAP_PX: f32 = 2.0;

pub(super) fn build_principles(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let rows = computed(move || listed_principles(store));
    let failed = move || {
        let project = page.project_id().get();
        let failed = page.principles().failed_projects();
        failed.with(|failed| failed.contains(&project))
    };
    let state = move || (rows.with(Vec::is_empty), failed(), page.loaded().get());
    dynamic(state, move |state| match state {
        (false, ..) => {
            let group = move |disabled: bool| {
                let rows = computed(move || {
                    let mut rows = rows.get();
                    rows.retain(|row| (row.usage == AssetUsage::Disabled) == disabled);
                    rows
                });
                let heading = when(
                    move || disabled && rows.with(|rows| !rows.is_empty()),
                    move || group_heading(move || format!("已停用 · {}", rows.with(Vec::len))),
                );
                let list = each(rows, Clone::clone, move |row| build_row(store, row))
                    .container(widget(Stack::column(ROW_GAP_PX).width(LengthSpec::Fill)));
                widget(Stack::column(0.0).width(LengthSpec::Fill)).children((heading, list))
            };
            scrolled_groups("设计原则列表", None, (group(false), group(true))).into_any()
        }
        (_, true, _) => load_failed(
            "设计原则没有读取成功",
            "再试一次",
            target_ids::PRINCIPLES_RETRY,
            || ProjectPageMsg::Reload,
        )
        .into_any(),
        (_, _, false) => widget(centered_empty_slot())
            .children(widget(
                Text::new("正在读取…").color(SemanticColorRole::Muted),
            ))
            .into_any(),
        _ => widget(centered_empty_slot())
            .children(
                empty_state("还没有设计原则")
                    .message(Some(Arc::from("写下这个项目的设计取舍，让代理照着做"))),
            )
            .into_any(),
    })
}

fn build_row(store: Store<WorkbenchStore>, shown: PrincipleRow) -> impl IntoView {
    let principles = store.project_page().principles();
    let PrincipleRow {
        key,
        title,
        scope,
        usage,
        unsaved,
    } = shown;
    let spoken = [title.as_str(), scope.as_str(), usage_label(usage)];
    let mut spoken: Vec<&str> = spoken.into_iter().filter(|part| !part.is_empty()).collect();
    spoken.extend(unsaved.then_some("未保存"));
    let mut item = ListItem::new(spoken.join("，"));
    item.auto_height = false;
    item.style.control_padding_x = None;
    item.style = item.style.clone().radius(RadiusTier::Md);
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    layout.min_height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.padding_left = Some(LengthSpec::Px(ROW_INSET_PX));
    layout.padding_right = Some(LengthSpec::Px(ROW_INSET_PX));

    let badge = |label: &'static str, tone| status_badge(label).tone(tone).compact(true);
    let tone = match usage {
        AssetUsage::Always => StatusTone::Info,
        AssetUsage::WithTask | AssetUsage::Disabled => StatusTone::Neutral,
    };
    let scope = (!scope.is_empty()).then(|| {
        widget(hint().truncating())
            .min_width(LengthSpec::Px(0.0))
            .value(scope)
    });
    let content = widget(row(8.0)).children((
        widget(
            Stack::column(0.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((truncating_text(title), scope)),
        unsaved.then(|| badge("未保存", StatusTone::Warning)),
        badge(usage_label(usage), tone),
    ));
    let (target, selected) = (target_ids::principle_row_target_id(&key), key.clone());
    bind_target(
        widget(item)
            .bind(move |item| item.selected = principles.selected().get() == selected)
            .content(content)
            .on(move |_: &Activate| show_principle(store, key.clone())),
        target,
    )
}
