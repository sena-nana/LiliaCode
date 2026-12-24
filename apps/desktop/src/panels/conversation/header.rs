//! The title of the conversation with its labels and what it was forked from.

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{IntoView, Store, StorePath, computed, dynamic, widget};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, SemanticColorRole, Stack, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingStep, TextWeight, TypeRole};

use crate::messages::{DesktopMessage, ShellMsg};
use crate::panels::truncating_text;
use crate::store::{ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, shortened};
use crate::target_ids::{self, bind_target};

/// What a conversation was forked from. A deleted one has no title any more.
#[derive(Clone, PartialEq)]
struct ForkSource {
    id: String,
    title: Option<String>,
}

fn active_fork_source(store: Store<WorkbenchStore>) -> Option<ForkSource> {
    let shell = store.shell();
    let active = shell.active_conversation_id().get();
    shell.conversations().with(|rows| {
        let own = rows.iter().find(|row| row.id == active)?;
        let id = own.forked_from.clone()?;
        let source = rows.iter().find(|row| row.id == id);
        let title = source.map(|source| source.title.clone());
        Some(ForkSource { id, title })
    })
}

/// Only for a conversation that has more to show than its title.
pub(super) fn build_conversation_header(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let shown = computed(move || {
        let active = shell.active_conversation_id().get();
        let (title, labels) = shell.conversations().with(|rows| {
            let own = rows.iter().find(|row| row.id == active)?;
            Some((own.title.clone(), own.labels.clone()))
        })?;
        let source = active_fork_source(store);
        (!labels.is_empty() || source.is_some()).then_some((title, labels, source))
    });
    dynamic(
        move || shown.get(),
        |shown| {
            let Some((title, labels, source)) = shown else {
                return ().into_any();
            };
            let title = truncating_text(title.clone())
                .bind(|text| *text = text.clone().weight(TextWeight::Semibold));
            let labels: Vec<_> = labels.iter().map(|label| build_label(label)).collect();
            widget(
                Stack::bar(0.0)
                    .wrap(true)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .shrink(0.0)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.theme.padding_bottom =
                            Some(nana_ui::theme::ThemeToken::Space(SpacingStep::Sm).into());
                    }),
            )
            .children((title, labels, source.clone().map(build_source)))
            .into_any()
        },
    )
}

fn build_label(label: &str) -> impl IntoView {
    widget(
        Stack::row(0.0)
            .surface(SemanticColorRole::Subtle)
            .radius(RadiusTier::Full)
            .padding_step(SpacingStep::Sm, SpacingStep::Xxs)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(truncating_text(label.to_owned()).bind(|text| {
        *text = text
            .clone()
            .role(TypeRole::Hint)
            .weight(TextWeight::Medium)
            .color(SemanticColorRole::Muted);
    }))
}

fn build_source(ForkSource { id, title }: ForkSource) -> impl IntoView {
    let Some(title) = title else {
        return bind_target(
            widget(
                Text::new("分叉自已删除的会话")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted),
            ),
            target_ids::CONVERSATION_SOURCE,
        )
        .into_any();
    };
    bind_target(
        widget(
            Button::new(format!("分叉自：{}", shortened(&title)))
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::CHEVRON_LEFT)
                .accessible_name(format!("打开来源会话：{title}")),
        )
        .flex_shrink(1.0)
        .min_width(LengthSpec::Px(0.0))
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(ShellMsg::SelectConversation(
                id.clone(),
            )));
        }),
        target_ids::CONVERSATION_SOURCE,
    )
    .into_any()
}

/// Below the last message that the fork took over.
pub(super) fn build_fork_divider(store: Store<WorkbenchStore>) -> impl IntoView {
    let line = || {
        widget(
            Stack::row(0.0)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0))
                .surface(SemanticColorRole::BorderSoft)
                .with_layout(|layout| layout.height = Some(LengthSpec::Px(HAIRLINE))),
        )
    };
    let text = computed(move || {
        let source = active_fork_source(store).and_then(|source| source.title);
        match source {
            Some(title) => format!("以上内容来自“{}”", shortened(&title)),
            None => String::from("以上内容来自已删除的会话"),
        }
    });
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Md)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0))
            .padding_xy(0.0, nana_ui::theme::space::MD),
    )
    .children((
        line(),
        bind_target(
            widget(
                Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted)
                    .truncating(),
            )
            .flex_shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .value(move || text.get()),
            target_ids::CONVERSATION_FORK_DIVIDER,
        ),
        line(),
    ))
}
