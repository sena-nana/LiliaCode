use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, divider, empty_state, status_badge, text, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, LengthSpec, SemanticColorRole, Stack, StatusTone,
    Text, WhiteSpaceSpec,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};

use crate::panels::vertical_fill_scroll;
use crate::store::{
    TerminalRecordRowStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::view::DesktopMessage;

fn terminal_output_text(role: SemanticColorRole) -> Text {
    let mut output = Text::new("").role(TypeRole::Meta).color(role);
    let layout = Arc::make_mut(&mut output.style.layout);
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.white_space = WhiteSpaceSpec::PreWrap;
    layout.text_ext.font_family = Some(String::from("Cascadia Mono"));
    output
}

pub fn build_terminal_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let summary_bar = widget(
        Stack::bar(space::SM)
            .wrap(true)
            .align(AlignSpec::Center)
            .padding_xy(space::XXXL, space::LG)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        text("已执行命令输出").foreground(Some(SemanticColorRole::Muted)),
        widget(Stack::spacer()),
        status_badge(move || {
            let count = store.terminal_records().len();
            Arc::from(format!("{count} 条记录"))
        })
        .tone(StatusTone::Neutral)
        .compact(true),
    ));

    let focus_banner = when(
        move || !store.activity_focus_id().get().is_empty(),
        move || {
            widget(
                Stack::bar(space::XS)
                    .align(AlignSpec::Center)
                    .padding_xy(space::XXXL, space::SM)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(Text::new("").color(SemanticColorRole::Text).truncating())
                    .value(move || format!("仅看命令 #{}", store.activity_focus_id().get())),
                widget(Stack::spacer()),
                widget(
                    Button::new("查看全部")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                        tab: WorkbenchTab::Terminal,
                        focus_id: None,
                    });
                }),
            ))
        },
    );

    let list_body = widget(
        Stack::column(space::XL)
            .padding_xy(space::XXXL, space::XL)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || store.terminal_records().is_empty(),
            || {
                empty_state("暂无终端执行记录")
                    .message(Some(Arc::from(
                        "已批准的终端命令执行记录及输出将显示在此处。",
                    )))
                    .compact(true)
            },
        ),
        store
            .terminal_records()
            .keyed(|row| row.id.clone())
            .each(move |row| {
                let row_id = row.id().get_untracked();
                widget(
                    Stack::column(space::SM)
                        .padding_xy(space::XXL, space::XL)
                        .surface(SemanticColorRole::Surface)
                        .border(SemanticColorRole::BorderSoft, 1.0)
                        .radius(RadiusTier::Md)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .visible(move || {
                    let focus = store.activity_focus_id().get();
                    focus.is_empty() || focus == row_id
                })
                .children((
                    widget(
                        Stack::bar(space::XS)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new("")
                                .weight(TextWeight::Medium)
                                .color(SemanticColorRole::Text)
                                .truncating(),
                        )
                        .value(move || {
                            let summary = row.call_summary().get();
                            if let Some(rest) = summary.strip_prefix("terminal.exec") {
                                format!("终端命令{rest}")
                            } else {
                                summary
                            }
                        }),
                        widget(Stack::spacer()),
                        text(row.duration_label())
                            .foreground(Some(SemanticColorRole::Muted))
                            .visible(move || !row.duration_label().get().is_empty()),
                        status_badge(move || Arc::<str>::from(row.exit_label().get()))
                            .tone(move || {
                                if row.is_error().get() {
                                    StatusTone::Danger
                                } else {
                                    StatusTone::Success
                                }
                            })
                            .compact(true),
                    )),
                    when(
                        move || !row.stdout().get().is_empty(),
                        move || {
                            widget(
                                Stack::column(space::XS)
                                    .padding_xy(space::XL, space::LG)
                                    .surface(SemanticColorRole::Subtle)
                                    .border(SemanticColorRole::BorderSoft, 1.0)
                                    .radius(RadiusTier::Sm)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    Text::new("标准输出")
                                        .role(TypeRole::Hint)
                                        .weight(TextWeight::Semibold)
                                        .color(SemanticColorRole::Muted),
                                ),
                                widget(terminal_output_text(SemanticColorRole::Text))
                                    .value(row.stdout()),
                            ))
                        },
                    ),
                    when(
                        move || !row.stderr().get().is_empty(),
                        move || {
                            widget(
                                Stack::column(space::XS)
                                    .padding_xy(space::XL, space::LG)
                                    .surface(SemanticColorRole::Subtle)
                                    .border(SemanticColorRole::Danger, 1.0)
                                    .radius(RadiusTier::Sm)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                            .children((
                                widget(
                                    Text::new("标准错误")
                                        .role(TypeRole::Hint)
                                        .weight(TextWeight::Semibold)
                                        .color(SemanticColorRole::Danger),
                                ),
                                widget(terminal_output_text(SemanticColorRole::Danger))
                                    .value(row.stderr()),
                            ))
                        },
                    ),
                ))
            })
            .gap(space::MD),
    ));

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        summary_bar,
        focus_banner,
        divider(),
        widget(vertical_fill_scroll("终端记录")).children(list_body),
    ))
}
