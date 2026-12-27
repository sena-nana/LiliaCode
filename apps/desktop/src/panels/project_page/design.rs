//! The design principles and diagrams of a project, the principles that are not used any more at
//! the end.

use lilia_contracts::{AssetKind, AssetUsage};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, Store, StorePath, button, computed, dynamic, each, status_badge, when,
    widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, FlexWrap, LengthSpec, ListItem,
    PopoverAlignment, SemanticColorRole, Stack, StatusTone, Text,
};
use nana_ui::theme::RadiusTier;

use super::list::{ROW_INSET_PX, group_heading, load_failed, scrolled_groups};
use super::parts::{hint, row};
use super::send;
use crate::messages::{AssetMsg, ProjectPageMsg};
use crate::panels::{centered_empty_slot, truncating_text};
use crate::store::{
    AssetRow, AssetsStoreStoreFields, ProjectPageStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, listed_assets, new_asset_key, usage_label,
};
use crate::target_ids::{self, bind_target};

const ROW_HEIGHT_PX: f32 = 48.0;
const ROW_GAP_PX: f32 = 2.0;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Group {
    Principles,
    Diagrams,
    Disabled,
}

impl Group {
    fn of(row: &AssetRow) -> Self {
        match (row.kind, row.usage) {
            (AssetKind::Diagram, _) => Self::Diagrams,
            (AssetKind::Principle, AssetUsage::Disabled) => Self::Disabled,
            (AssetKind::Principle, _) => Self::Principles,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Principles => "设计原则",
            Self::Diagrams => "架构图",
            Self::Disabled => "已停用",
        }
    }
}

pub(super) fn build_design(store: Store<WorkbenchStore>) -> impl IntoView {
    let page = store.project_page();
    let rows = computed(move || listed_assets(store));
    let failed = move || {
        let project = page.project_id().get();
        let failed = page.assets().failed_projects();
        failed.with(|failed| failed.contains(&project))
    };
    let state = move || (rows.with(Vec::is_empty), failed(), page.loaded().get());
    dynamic(state, move |state| match state {
        (true, true, _) => load_failed(
            "设计原则和架构图没有读取成功",
            "再试一次",
            target_ids::ASSETS_RETRY,
            || ProjectPageMsg::Reload,
        )
        .into_any(),
        (true, _, false) => widget(centered_empty_slot())
            .children(widget(
                Text::new("正在读取…").color(SemanticColorRole::Muted),
            ))
            .into_any(),
        _ => {
            let group = |group| build_group(store, rows, group);
            scrolled_groups(
                "设计原则和架构图",
                None,
                (
                    group(Group::Principles),
                    group(Group::Diagrams),
                    group(Group::Disabled),
                ),
            )
            .into_any()
        }
    })
}

fn build_group(
    store: Store<WorkbenchStore>,
    all: Computed<Vec<AssetRow>>,
    group: Group,
) -> impl IntoView {
    let rows = computed(move || {
        let mut rows = all.get();
        rows.retain(|row| Group::of(row) == group);
        rows
    });
    let heading = when(
        move || group != Group::Disabled || rows.with(|rows| !rows.is_empty()),
        move || {
            group_heading(move || match rows.with(Vec::len) {
                0 => String::from(group.name()),
                count => format!("{} · {count}", group.name()),
            })
        },
    );
    let list = each(rows, Clone::clone, move |row| build_row(store, row))
        .container(widget(Stack::column(ROW_GAP_PX).width(LengthSpec::Fill)));
    // The list still holds what others wrote, so nobody may say that there is nothing.
    let failed = move || {
        let page = store.project_page();
        let project = page.project_id().get();
        let failed = page.assets().failed_projects();
        failed.with(|failed| failed.contains(&project))
    };
    let empty = dynamic(
        move || (rows.with(Vec::is_empty) && !failed()).then_some(group),
        move |group| match group {
            Some(Group::Principles) => {
                build_empty("还没有设计原则", "写下这个项目的设计取舍，让代理照着做", ()).into_any()
            }
            Some(Group::Diagrams) => build_empty(
                "还没有架构图",
                "画出主要部分和它们之间的连接",
                build_first_diagram(store),
            )
            .into_any(),
            _ => ().into_any(),
        },
    );
    widget(Stack::column(0.0).width(LengthSpec::Fill)).children((heading, list, empty))
}

fn build_empty(title: &'static str, text: &'static str, actions: impl IntoView) -> impl IntoView {
    widget(
        Stack::column(2.0)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .padding_xy(ROW_INSET_PX, 6.0),
    )
    .children((
        widget(Text::new(title)),
        widget(Text::new(text).color(SemanticColorRole::Muted)),
        actions,
    ))
}

fn build_first_diagram(store: Store<WorkbenchStore>) -> impl IntoView {
    widget(
        Stack::row(8.0)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| {
                layout.flex_wrap = FlexWrap::Wrap;
                layout.padding_top = Some(LengthSpec::Px(8.0));
            }),
    )
    .children((
        bind_target(
            button("让代理画一张")
                .kind(ButtonKind::Subtle)
                .icon(tabler::MESSAGE)
                .disabled(move || is_starting(store))
                .on_cx(|_, _: &Activate, cx| send(cx, AssetMsg::LetAgentDraw(None))),
            target_ids::DIAGRAMS_EMPTY_LET_AGENT,
        ),
        bind_target(
            button("自己画")
                .kind(ButtonKind::Ghost)
                .on_cx(|_, _: &Activate, cx| send(cx, AssetMsg::OpenNew(AssetKind::Diagram))),
            target_ids::DIAGRAMS_EMPTY_NEW,
        ),
    ))
}

/// Whether a conversation about a new diagram is being opened.
fn is_starting(store: Store<WorkbenchStore>) -> bool {
    let page = store.project_page();
    let key = new_asset_key(AssetKind::Diagram, &page.project_id().get());
    page.starting().with(|starting| starting.contains(&key))
}

pub(super) fn build_create(store: Store<WorkbenchStore>, compact: bool) -> impl IntoView {
    let menu = ActionMenu::new()
        .accessible_name("新建")
        .alignment(PopoverAlignment::End);
    let menu = if compact {
        menu.trigger_icon(tabler::PLUS, "新建")
            .trigger_kind(ButtonKind::Ghost)
            .compact_trigger(true)
    } else {
        menu.picker_trigger(Some(tabler::PLUS), "新建")
            .trigger_kind(ButtonKind::Primary)
    };
    bind_target(
        widget(menu).with(move |menu| {
            for (label, kind, target) in [
                ("设计原则", AssetKind::Principle, target_ids::PRINCIPLES_NEW),
                ("架构图", AssetKind::Diagram, target_ids::DIAGRAMS_NEW),
            ] {
                menu.add(bind_target(
                    widget(ActionMenuItem::new(label))
                        .on_cx(move |_, _: &Activate, cx| send(cx, AssetMsg::OpenNew(kind))),
                    target,
                ));
            }
            menu.add(bind_target(
                widget(ActionMenuItem::new("让代理画一张").leading(tabler::MESSAGE))
                    .bind(move |item| item.disabled = is_starting(store))
                    .on_cx(|_, _: &Activate, cx| send(cx, AssetMsg::LetAgentDraw(None))),
                target_ids::DIAGRAMS_LET_AGENT,
            ));
        }),
        target_ids::DESIGN_NEW,
    )
}

fn build_row(store: Store<WorkbenchStore>, shown: AssetRow) -> impl IntoView {
    let assets = store.project_page().assets();
    let AssetRow {
        key,
        kind,
        title,
        details,
        usage,
        version,
        unsaved,
    } = shown;
    let badge = |label: String, tone| status_badge(label).tone(tone).compact(true);
    let state = match (kind, version) {
        (AssetKind::Principle, _) => Some(String::from(usage_label(usage))),
        (AssetKind::Diagram, version) => version.map(|number| format!("版本 {number}")),
    };
    let mut spoken = vec![title.clone()];
    spoken.extend(details.iter().cloned());
    spoken.extend(state.clone());
    spoken.extend(unsaved.then(|| String::from("未保存")));
    let mut item = ListItem::new(spoken.join("，"));
    item.auto_height = false;
    item.style.set_control_padding_x(None);
    item.style = item.style.clone().radius(RadiusTier::Md);
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    layout.min_height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.padding_left = Some(LengthSpec::Px(ROW_INSET_PX));
    layout.padding_right = Some(LengthSpec::Px(ROW_INSET_PX));

    let tone = match (kind, usage) {
        (AssetKind::Principle, AssetUsage::Always) => StatusTone::Info,
        _ => StatusTone::Neutral,
    };
    let details = (!details.is_empty()).then(|| {
        let details = details.into_iter().map(|text| {
            widget(hint().truncating())
                .min_width(LengthSpec::Px(0.0))
                .value(text)
        });
        widget(row(12.0)).children(details.collect::<Vec<_>>())
    });
    let content = widget(row(8.0)).children((
        widget(
            Stack::column(0.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((truncating_text(title), details)),
        unsaved.then(|| badge(String::from("未保存"), StatusTone::Warning)),
        state.map(|state| badge(state, tone)),
    ));
    let (target, selected) = (target_ids::asset_row_target_id(&key), key.clone());
    bind_target(
        widget(item)
            .bind(move |item| item.selected = assets.selected().get() == selected)
            .content(content)
            .on_cx(move |_, _: &Activate, cx| send(cx, AssetMsg::Open(key.clone()))),
        target,
    )
}
