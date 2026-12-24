//! The labels of one conversation, to tick and to add.

use lilia_product::{LABEL_MAX_CHARS, clean_label, same_label};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    Computed, IntoView, Signal, Store, StorePath, computed, divider, each, node_ref, on_mount,
    search_input, signal, use_context, when, widget,
};
use nana_ui::runtime::{
    ActionMenuItem, Activate, ControlSize, LengthSpec, MenuItemMark, ScrollAxes, ScrollView,
    SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{SpacingStep, TypeRole};

use super::context_menu::{back_item, menu_items_column};
use crate::messages::{DesktopMessage, ShellMsg};
use crate::store::{ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, labels_of};
use crate::target_ids::{self, bind_target};
use crate::view::DesktopDispatcher;

const LIST_MAX_HEIGHT_PX: f32 = 240.0;

/// What the text in the field would add.
#[derive(Clone, PartialEq)]
enum NewLabel {
    None,
    TooLong,
    Add(String),
}

pub(super) fn build_label_items(
    store: Store<WorkbenchStore>,
    conversation_id: &str,
) -> impl IntoView {
    let shell = store.shell();
    let dispatcher = use_context::<DesktopDispatcher>();
    let query = signal(String::new());
    let in_use = computed(move || shell.conversations().with(|rows| labels_of(rows)));
    let own_id = conversation_id.to_owned();
    let own = computed(move || {
        shell.conversations().with(|rows| {
            let own = rows.iter().find(|row| row.id == own_id);
            own.map(|row| row.labels.clone()).unwrap_or_default()
        })
    });
    let found = computed(move || {
        let search = query.with(|text| text.trim().to_lowercase());
        let mut labels = in_use.get();
        labels.retain(|label| label.to_lowercase().contains(&search));
        labels
    });
    let new_label = computed(move || {
        let Some(label) = query.with(|text| clean_label(text)) else {
            return NewLabel::None;
        };
        if in_use.with(|labels| labels.iter().any(|other| same_label(other, &label))) {
            NewLabel::None
        } else if label.chars().count() > LABEL_MAX_CHARS {
            NewLabel::TooLong
        } else {
            NewLabel::Add(label)
        }
    });
    let id = conversation_id.to_owned();
    let add = move |label: String| {
        DesktopMessage::from(ShellMsg::AddConversationLabel {
            conversation_id: id.clone(),
            label,
        })
    };

    let submit = add.clone();
    let input = node_ref();
    let field = bind_target(
        widget(menu_items_column()),
        target_ids::CONVERSATION_LABEL_FIELD,
    )
    .children(
        search_input(query)
            .placeholder("搜索或新建标签")
            .accessible_name("搜索或新建标签")
            .clear_label("清空")
            .size(ControlSize::Small)
            .node_ref(input)
            .on_submit(move |text| {
                let Some(typed) = clean_label(&text) else {
                    return;
                };
                let label = match new_label.get() {
                    NewLabel::Add(label) => label,
                    NewLabel::None => typed,
                    NewLabel::TooLong => return,
                };
                if let Some(dispatcher) = &dispatcher {
                    dispatcher.dispatch(submit(label));
                }
                query.set(String::new());
            }),
    );
    on_mount(move |cx| {
        if let Some(node) = input.get_untracked()
            && let Some(document) = cx.world().document_of(node)
        {
            let _ = cx.focus_node(document, node);
        }
    });

    let id = conversation_id.to_owned();
    let rows = each(found, Clone::clone, move |label| {
        let (ticked, conversation_id) = (label.clone(), id.clone());
        let target = target_ids::conversation_label_choice_target_id(&label);
        bind_target(
            widget(ActionMenuItem::new(label.clone()).keep_open(true))
                .bind(move |item| {
                    item.mark = MenuItemMark::Check(own.with(|own| own.contains(&ticked)));
                })
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        ShellMsg::ToggleConversationLabel {
                            conversation_id: conversation_id.clone(),
                            label: label.clone(),
                        },
                    ));
                }),
            target,
        )
    });
    let list = widget(
        ScrollView::new(ScrollAxes::Vertical)
            .label("标签")
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.max_height = Some(LengthSpec::Px(LIST_MAX_HEIGHT_PX));
            }),
    )
    .children(widget(menu_items_column()).children(rows));

    widget(menu_items_column()).children((
        back_item(),
        field,
        when(
            move || in_use.with(Vec::is_empty) && new_label.get() == NewLabel::None,
            || note("还没有标签"),
        ),
        list,
        when(
            move || new_label.get() == NewLabel::TooLong,
            || note(format!("标签最多 {LABEL_MAX_CHARS} 个字")),
        ),
        when(
            move || matches!(new_label.get(), NewLabel::Add(_)),
            move || add_item(new_label, query, add.clone()),
        ),
    ))
}

fn add_item(
    new_label: Computed<NewLabel>,
    query: Signal<String>,
    add: impl Fn(String) -> DesktopMessage + Send + 'static,
) -> impl IntoView {
    let item = widget(
        ActionMenuItem::new("新建标签")
            .leading(tabler::PLUS)
            .keep_open(true),
    )
    .bind(move |item| {
        if let NewLabel::Add(label) = new_label.get() {
            item.label = format!("新建标签“{label}”").into();
        }
    })
    .on_cx(move |_, _: &Activate, cx| {
        if let NewLabel::Add(label) = new_label.get() {
            cx.dispatch_program_all(add(label));
            query.set(String::new());
        }
    });
    (
        divider(),
        bind_target(item, target_ids::CONVERSATION_LABEL_ADD),
    )
}

fn note(text: impl Into<String>) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .padding_step(SpacingStep::Md, SpacingStep::Xs)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(widget(
        Text::new(text)
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted),
    ))
}
