use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, button, callout, dynamic, tag, watch_effect,
    widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Checkbox, Dialog, DialogToggled, IconButton, JustifySpec, LengthSpec,
    ModalInitialFocus, SemanticColorRole, Stack, StatusTone, Text, ToggleChanged,
};
use nana_ui::theme::{HAIRLINE, SpacingRole, SpacingStep, TypeRole};
use nana_ui::{ButtonKind, DialogSize};

use crate::messages::{DesktopMessage, PluginMsg};
use crate::panels::project_command::{monospace, wrapped};
use crate::panels::{dialog_body, surface_item_card, tool_consent};
use crate::store::{
    OfferedPlugin, PluginsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    has_blocking_interaction, put_off_plugin_offer,
};
use crate::target_ids::{self, bind_target};
use crate::view::path_lists::column;

fn card(store: Store<WorkbenchStore>, plugin: &OfferedPlugin) -> AnyView {
    let offer = store.plugins().offer();
    let id = plugin.start.plugin_id.clone();
    let target = format!("{}{id}", target_ids::PLUGIN_OFFER_TICK_PREFIX);
    let shown = id.clone();
    let tick = widget(Checkbox::new(plugin.name.clone(), false))
        .checked(move || {
            offer.with(|offer| offer.as_ref().is_some_and(|it| it.ticked.contains(&shown)))
        })
        .on_cx(move |_, toggled: &ToggleChanged, _| {
            offer.update(|offer| {
                let Some(offer) = offer else { return };
                if toggled.checked {
                    offer.ticked.insert(id.clone());
                } else {
                    offer.ticked.remove(&id);
                }
            });
        });
    let warning = SemanticColorRole::Warning;
    let changed = plugin.changed.then(|| {
        let text = "启动命令或不询问的工具有变化，需要重新允许";
        widget(wrapped(text, TypeRole::Hint, warning))
    });
    let command: Vec<AnyView> = plugin
        .start
        .command
        .split('\n')
        .map(|line| widget(monospace(line.to_owned())).into_any())
        .collect();
    let tools: Vec<AnyView> = plugin
        .tools
        .iter()
        .map(|tool| {
            let mut name = monospace(tool.name.clone()).color(SemanticColorRole::Text);
            name.style.layout_mut().min_width = Some(LengthSpec::Px(0.0));
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(name).flex_shrink(1.0),
                widget(Stack::spacer()),
                tool_consent(tool.asks),
            ))
            .into_any()
        })
        .collect();
    let gives_context = plugin.gives_context.then(|| {
        let text = "会向代理提供背景信息";
        widget(wrapped(text, TypeRole::Hint, SemanticColorRole::Text))
    });
    let mut frame = surface_item_card(SpacingStep::Sm);
    frame.style = frame
        .style
        .clone()
        .border(SemanticColorRole::Border, HAIRLINE);
    widget(frame)
        .children((
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                bind_target(tick, target)
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0)),
                // The name is free, the id is where the plugin lies.
                widget(monospace(plugin.start.plugin_id.clone())).flex_shrink(0.0),
                widget(Stack::spacer()),
                tag(format!("v{}", plugin.version)),
            )),
            changed,
            command,
            tools,
            gives_context,
        ))
        .into_any()
}

fn answer(allowed: bool) -> DesktopMessage {
    PluginMsg::AnswerOffer { allowed }.into()
}

pub(super) fn build_plugin_offer_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let offer = store.plugins().offer();
    // What the agent waits for comes first.
    watch_effect(move || {
        if has_blocking_interaction(store) {
            put_off_plugin_offer(store);
        }
    });
    let content = dynamic(
        move || offer.get().map(|offer| offer.plugins).unwrap_or_default(),
        move |plugins| {
            let cards: Vec<AnyView> = plugins.iter().map(|plugin| card(store, plugin)).collect();
            widget(column(SpacingStep::Md)).children(cards).into_any()
        },
    );
    let explanation = "允许后，选中的程序会在你的电脑上运行。请只允许你信任的扩展。";
    let body = widget(column(SpacingStep::Md)).children((
        widget(
            Text::new(explanation)
                .role(TypeRole::Body)
                .color(SemanticColorRole::Muted),
        ),
        dialog_body(
            "新的扩展",
            content,
            callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, || {
                String::from("程序以你的用户权限运行，没有隔离；之后修改它的文件不会再询问")
            })
            .quiet(),
        ),
    ));
    bind_target(
        widget(
            Dialog::new("新的扩展")
                .size(DialogSize::Medium)
                // Whoever is typing when it opens must not allow anything by accident.
                .initial_focus(ModalInitialFocus::Surface),
        )
        .entity_ref(dialog_ref)
        .open(move || offer.get().is_some())
        .body(body)
        .close_action(widget(IconButton::tool(tabler::X, "暂不运行")).on_cx(
            |_, _: &Activate, cx| {
                cx.dispatch_program_all(answer(false));
            },
        ))
        .footer(
            widget(
                Stack::row(0.0)
                    .gap_step(SpacingRole::Buttons)
                    .justify(JustifySpec::End)
                    .align(AlignSpec::Center)
                    .width(LengthSpec::Fill),
            )
            .children((
                bind_target(
                    button("暂不运行")
                        .kind(ButtonKind::Ghost)
                        .on_cx(|_, _: &Activate, cx| cx.dispatch_program_all(answer(false))),
                    target_ids::PLUGIN_OFFER_DECLINE,
                ),
                bind_target(
                    button("允许运行")
                        .kind(ButtonKind::Primary)
                        .disabled(move || offer.get().is_none_or(|offer| offer.ticked.is_empty()))
                        .on_cx(|_, _: &Activate, cx| cx.dispatch_program_all(answer(true))),
                    target_ids::PLUGIN_OFFER_ALLOW,
                ),
            )),
        )
        .on_cx(move |_, toggled: &DialogToggled, cx| {
            if !toggled.open && offer.get_untracked().is_some() {
                cx.dispatch_program_all(answer(false));
            }
        }),
        target_ids::PLUGIN_OFFER_DIALOG,
    )
}
