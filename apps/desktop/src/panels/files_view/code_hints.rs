use super::*;

fn turn(allowed: bool) -> DesktopMessage {
    CodingMsg::SetCodeHints(allowed).into()
}

fn turn_item(label: &'static str, icon: Icon, allowed: bool, target: &'static str) -> AnyView {
    bind_target(
        widget(ActionMenuItem::new(label).leading(icon))
            .on_cx(move |_, _: &Activate, cx| cx.dispatch_program_all(turn(allowed))),
        target,
    )
    .into_any()
}

/// Next to the button that saves `path`.
pub(super) fn code_hints_menu(state: CodeHints, path: &str) -> AnyView {
    let action = |label: &'static str,
                  icon: Icon,
                  target: &'static str,
                  message: fn(String) -> CodingMsg| {
        let path = path.to_owned();
        bind_target(
            widget(ActionMenuItem::new(label).leading(icon)).on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(message(path.clone())));
            }),
            target,
        )
        .into_any()
    };
    let items = if state == CodeHints::On {
        vec![
            action(
                "转到定义 (F12)",
                tabler::ARROW_RIGHT,
                target_ids::FILES_LSP_DEFINITION,
                |path| CodingMsg::LspGotoDefinition { path, cursor: None },
            ),
            action(
                "类型悬停信息",
                tabler::INFO_CIRCLE,
                target_ids::FILES_LSP_HOVER,
                |path| CodingMsg::LspHover { path, cursor: None },
            ),
            action(
                "查找引用",
                tabler::SEARCH,
                target_ids::FILES_LSP_REFERENCES,
                |path| CodingMsg::LspFindReferences { path, cursor: None },
            ),
            action(
                "刷新诊断",
                tabler::REFRESH,
                target_ids::FILES_LSP_REFRESH_DIAGS,
                CodingMsg::LspRefreshDiagnostics,
            ),
            turn_item(
                "关闭代码提示",
                tabler::BULB_OFF,
                false,
                target_ids::FILES_CODE_HINTS_OFF,
            ),
        ]
    } else {
        vec![turn_item(
            "开启代码提示",
            tabler::BULB,
            true,
            target_ids::FILES_CODE_HINTS_ON,
        )]
    };
    bind_target(
        widget(
            ActionMenu::new()
                .picker_trigger(None, "代码提示")
                .trigger_kind(ButtonKind::Ghost)
                .placement(PopoverPlacement::Bottom)
                .alignment(PopoverAlignment::End),
        )
        .children(items),
        target_ids::FILES_CODE_HINTS_MENU,
    )
    .into_any()
}

/// Asks once for each project, above the text of a file.
pub(super) fn code_hints_question() -> impl IntoView {
    let copy = |text: &'static str, role: TypeRole, color: SemanticColorRole| {
        widget(Text::new(text).role(role).color(color)).min_width(LengthSpec::Px(0.0))
    };
    let answer = |label: &'static str, kind: ButtonKind, allowed: bool, target: &'static str| {
        bind_target(
            widget(Button::new(label).kind(kind).size(ControlSize::Small))
                .on_cx(move |_, _: &Activate, cx| cx.dispatch_program_all(turn(allowed))),
            target,
        )
    };
    let mut card = surface_item_card(SpacingStep::Sm);
    card.style = card
        .style
        .clone()
        .border(SemanticColorRole::Border, HAIRLINE);
    widget(
        Stack::column(0.0)
            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children(
        widget(card).children((
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Start)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    IconGlyph::new(tabler::BULB)
                        .role(SemanticColorRole::Muted)
                        .size_theme(ThemeToken::Line(LineRole::Line).into())
                        .decorative(),
                )
                .flex_shrink(0.0),
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xxs)
                        .grow(1.0)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    copy("代码提示没有开启", TypeRole::Body, SemanticColorRole::Text),
                    copy(
                        "开启后可以显示错误、跳转到定义。它会运行这个项目里的构建脚本，请只对你信任的项目开启。",
                        TypeRole::Hint,
                        SemanticColorRole::Muted,
                    ),
                )),
            )),
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingRole::Buttons)
                    .justify(JustifySpec::End)
                    .align(AlignSpec::Center),
            )
            .children((
                answer(
                    "不再提示",
                    ButtonKind::Ghost,
                    false,
                    target_ids::FILES_CODE_HINTS_ASK_OFF,
                ),
                answer(
                    "开启",
                    ButtonKind::Subtle,
                    true,
                    target_ids::FILES_CODE_HINTS_ASK_ON,
                ),
            )),
        )),
    )
}
