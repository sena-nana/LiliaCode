use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, divider, dynamic, empty_state, status_badge, text,
    text_input, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, DiffEvent, DiffHunk,
    DiffLayout, DiffLine, DiffView, LengthSpec, PopoverPlacement, ScrollAxes, ScrollView,
    SemanticColorRole, Stack, StatusTone, Text, TextHorizontalAlignment, TextSubmitted,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};

use crate::panels::vertical_fill_scroll;
use crate::store::{
    DiffFileRow, DiffHunkRow, GitStatusEntryRowStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::view::DesktopMessage;

const SPLIT_DIFF_MIN_WIDTH_PX: f32 = 920.0;
const WIDE_DIFF_THRESHOLD_PX: u32 = 580;
const WIDE_DIFF_LIST_WIDTH_PX: f32 = 248.0;
const COMPACT_DIFF_LIST_HEIGHT_PX: f32 = 176.0;

pub fn build_diff_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let toolbar = widget(
        Stack::bar(space::SM)
            .wrap(true)
            .align(AlignSpec::Center)
            .padding_xy(space::XXL, space::MD)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        status_badge(move || {
            if store.git_is_repo().get() {
                let branch = store.git_branch().get();
                if branch.is_empty() {
                    Arc::from("游离指针")
                } else {
                    Arc::from(branch)
                }
            } else {
                Arc::from("未关联代码仓库")
            }
        })
        .tone(move || {
            if store.git_is_repo().get() {
                StatusTone::Info
            } else {
                StatusTone::Neutral
            }
        })
        .compact(true),
        widget(Text::new("").color(SemanticColorRole::Muted).truncating())
            .flex_shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .value(move || {
                let total = store.git_entries().get().len();
                let staged = store
                    .git_entries()
                    .get()
                    .iter()
                    .filter(|e| e.bucket == "Staged")
                    .count();
                if total == 0 {
                    String::from("工作区干净")
                } else {
                    format!("{staged} 已暂存 · {} 未暂存", total.saturating_sub(staged))
                }
            }),
        widget(Stack::spacer()),
        widget(
            Button::new("未暂存")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small),
        )
        .kind(move || {
            if !store.diff_view_staged().get() {
                ButtonKind::Selected
            } else {
                ButtonKind::Subtle
            }
        })
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::SetDiffViewStaged(false));
        }),
        widget(
            Button::new("已暂存")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small),
        )
        .kind(move || {
            if store.diff_view_staged().get() {
                ButtonKind::Selected
            } else {
                ButtonKind::Subtle
            }
        })
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::SetDiffViewStaged(true));
        }),
    ));

    let commit_bar = when(
        move || store.git_is_repo().get(),
        move || {
            widget(
                Stack::bar(space::SM)
                    .align(AlignSpec::Center)
                    .padding_xy(space::XXL, space::SM)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Stack::fill_row(0.0)
                        .grow(1.0)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children(
                    text_input()
                        .placeholder("输入提交说明（提交已暂存更改）...")
                        .model(store.draft_commit_message())
                        .on_cx(|_, _: &TextSubmitted, cx| {
                            cx.dispatch_program_all(DesktopMessage::GitCommitChanges);
                        }),
                ),
                widget(
                    Button::new("提交")
                        .kind(ButtonKind::Primary)
                        .size(ControlSize::Small)
                        .icon(tabler::GIT_COMMIT),
                )
                .disabled(move || store.draft_commit_message().get().trim().is_empty())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::GitCommitChanges);
                }),
            ))
        },
    );

    let main_split = dynamic(
        move || store.inspector_width_px().get() >= WIDE_DIFF_THRESHOLD_PX,
        move |is_wide| {
            let list_el = build_diff_files_list(store);
            let detail_el = build_diff_detail_pane(store);
            if *is_wide {
                let left_col = widget(
                    Stack::fill_column(0.0)
                        .width(LengthSpec::Px(WIDE_DIFF_LIST_WIDTH_PX))
                        .grow(0.0)
                        .shrink(0.0)
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children(list_el);

                let v_divider = widget(
                    Stack::column(0.0)
                        .width(LengthSpec::Px(1.0))
                        .height(LengthSpec::Fill)
                        .surface(SemanticColorRole::BorderSoft),
                );

                widget(
                    Stack::fill_row(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((left_col, v_divider, detail_el))
                .into_any()
            } else {
                let top_pane = widget(
                    Stack::fill_column(0.0)
                        .width(LengthSpec::Fill)
                        .height(LengthSpec::Px(COMPACT_DIFF_LIST_HEIGHT_PX))
                        .grow(0.0)
                        .shrink(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children(list_el);

                widget(
                    Stack::fill_column(0.0)
                        .min_width(LengthSpec::Px(0.0))
                        .min_height(LengthSpec::Px(0.0)),
                )
                .children((top_pane, divider(), detail_el))
                .into_any()
            }
        },
    )
    .grow();

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        toolbar,
        commit_bar,
        divider(),
        main_split,
    ))
}

fn build_diff_files_list(store: Store<WorkbenchStore>) -> impl IntoView {
    let header = widget(
        Stack::bar(space::XS)
            .align(AlignSpec::Center)
            .padding_xy(space::LG, space::XS)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("变更文件")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Muted),
        ),
        widget(Stack::spacer()),
        when(
            move || !store.activity_focus_id().get().is_empty(),
            || {
                widget(
                    Button::new("全部")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                        tab: WorkbenchTab::Diff,
                        focus_id: None,
                    });
                })
            },
        ),
    ));

    let list_body = widget(
        Stack::column(space::XXS)
            .padding_xy(space::MD, space::SM)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || store.git_entries().is_empty(),
            move || {
                empty_state(if store.git_is_repo().get() {
                    "工作区无改动"
                } else {
                    "暂无状态记录"
                })
                .message(Some(Arc::from(store.git_status_summary().get())))
                .compact(true)
            },
        ),
        store
            .git_entries()
            .keyed(|entry| entry.id.clone())
            .each(move |entry| {
                let path = entry.path().get_untracked();
                let bucket = entry.bucket().get_untracked();
                let focus_path = path.clone();
                let active_path = path.clone();
                let stage_path = path.clone();
                let unstage_path = path.clone();
                let discard_path = path.clone();
                let is_staged = bucket == "Staged";

                widget(
                    Stack::bar(space::XXS)
                        .align(AlignSpec::Center)
                        .padding_xy(space::XS, 2.0)
                        .radius(RadiusTier::Sm)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .bind(move |row| {
                    let is_focused = store.activity_focus_id().get() == active_path;
                    *row = row.clone().surface(if is_focused {
                        SemanticColorRole::Selected
                    } else {
                        SemanticColorRole::Surface
                    });
                })
                .children((
                    widget(
                        Text::new(match bucket.as_str() {
                            "Staged" => "S",
                            "Unstaged" => "M",
                            "Untracked" => "?",
                            _ => "·",
                        })
                        .role(TypeRole::Hint)
                        .weight(TextWeight::Semibold)
                        .color(match bucket.as_str() {
                            "Staged" => SemanticColorRole::Success,
                            "Unstaged" => SemanticColorRole::Warning,
                            _ => SemanticColorRole::Muted,
                        }),
                    )
                    .flex_shrink(0.0),
                    widget(
                        Button::new(entry.path().get_untracked())
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small)
                            .content_align(TextHorizontalAlignment::Start),
                    )
                    .flex_grow(1.0)
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .label(entry.path())
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                            tab: WorkbenchTab::Diff,
                            focus_id: Some(focus_path.clone()),
                        });
                    }),
                    if is_staged {
                        widget(
                            ActionMenu::new()
                                .trigger_icon(tabler::DOTS, "文件操作")
                                .bare_trigger(true)
                                .compact_trigger(true)
                                .placement(PopoverPlacement::Left)
                                .width(136.0),
                        )
                        .children(
                            widget(ActionMenuItem::new("取消暂存").leading(tabler::ARROW_BACK_UP))
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::GitUnstageFile(
                                        unstage_path.clone(),
                                    ));
                                }),
                        )
                        .into_any()
                    } else {
                        widget(
                            ActionMenu::new()
                                .trigger_icon(tabler::DOTS, "文件操作")
                                .bare_trigger(true)
                                .compact_trigger(true)
                                .placement(PopoverPlacement::Left)
                                .width(136.0),
                        )
                        .children((
                            widget(ActionMenuItem::new("暂存").leading(tabler::PLUS)).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::GitStageFile(
                                        stage_path.clone(),
                                    ));
                                },
                            ),
                            widget(ActionMenuItem::new("放弃更改").leading(tabler::TRASH)).on_cx(
                                move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::GitDiscardFile(
                                        discard_path.clone(),
                                    ));
                                },
                            ),
                        ))
                        .into_any()
                    },
                ))
            })
            .gap(2.0),
    ));

    let list_scroll = widget(vertical_fill_scroll("变更文件列表")).children(list_body);
    let _ = store;

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((header, divider(), list_scroll))
}

fn build_diff_detail_pane(store: Store<WorkbenchStore>) -> impl IntoView {
    let files_detail_list = dynamic(
        move || {
            let view_staged = store.diff_view_staged().get();
            let files = if view_staged {
                store.staged_diff_files().get()
            } else {
                store.diff_files().get()
            };
            (
                store.activity_focus_id().get(),
                files,
                store.diff_split_layout().get(),
                view_staged,
            )
        },
        move |(focus, diff_files, is_split, view_staged)| {
            if diff_files.is_empty() {
                let msg = if *view_staged {
                    "当前暂无已暂存差异；可在文件列表暂存文件或变更块。"
                } else {
                    "当前暂无未暂存差异；修改项目文件或点击右上角刷新即可查看差异。"
                };
                return empty_state(if *view_staged {
                    "暂无已暂存变更"
                } else {
                    "暂无未暂存变更"
                })
                .message(Some(Arc::from(msg)))
                .compact(true)
                .into_any();
            }

            let target = if focus.is_empty() {
                diff_files.first()
            } else {
                diff_files.iter().find(|file| file.path == *focus)
            };

            let Some(file) = target else {
                return empty_state("未找到聚焦文件的差异")
                    .message(Some(Arc::from("请在左侧文件列表选择其他变更文件。")))
                    .compact(true)
                    .into_any();
            };

            build_diff_file_card(store, file, true, *is_split, *view_staged).into_any()
        },
    );

    let detail_body = widget(
        Stack::column(space::MD)
            .padding_xy(space::XL, space::LG)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || {
                if store.diff_view_staged().get() {
                    store.staged_diff_truncated().get()
                } else {
                    store.git_diff_truncated().get()
                }
            },
            || {
                status_badge("变更内容较长，已截断显示")
                    .tone(StatusTone::Warning)
                    .compact(true)
            },
        ),
        files_detail_list,
    ));

    widget(
        Stack::fill_column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children(widget(vertical_fill_scroll("文件变更详情")).children(detail_body))
}

fn build_diff_file_card(
    store: Store<WorkbenchStore>,
    file: &DiffFileRow,
    expand_diff: bool,
    is_split: bool,
    view_staged: bool,
) -> impl IntoView {
    let file_path = file.path.clone();
    let focus_path = file.path.clone();
    let file_action_path = file.path.clone();
    let file_discard_path = file.path.clone();
    let badge_text: Arc<str> = if file.is_binary {
        Arc::from("二进制文件")
    } else {
        Arc::from(format!("{} 处变更", file.hunk_count))
    };

    let header = widget(
        Stack::bar(space::XS)
            .wrap(true)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Button::new(file_path)
                .kind(ButtonKind::Text)
                .size(ControlSize::Small),
        )
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                tab: WorkbenchTab::Diff,
                focus_id: Some(focus_path.clone()),
            });
        }),
        widget(Stack::spacer()),
        (!expand_diff).then(|| {
            let preview_path = file.path.clone();
            widget(
                Button::new("展开差异")
                    .kind(ButtonKind::Text)
                    .size(ControlSize::Small),
            )
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                    tab: WorkbenchTab::Diff,
                    focus_id: Some(preview_path.clone()),
                });
            })
        }),
        if view_staged {
            widget(
                Button::new("取消暂存文件")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small),
            )
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::GitUnstageFile(file_action_path.clone()));
            })
            .into_any()
        } else {
            widget(Stack::row(space::XXS).shrink(0.0))
                .children((
                    widget(
                        Button::new("暂存文件")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::GitStageFile(
                            file_action_path.clone(),
                        ));
                    }),
                    widget(
                        Button::new("放弃文件")
                            .kind(ButtonKind::Danger)
                            .size(ControlSize::Small),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::GitDiscardFile(
                            file_discard_path.clone(),
                        ));
                    }),
                ))
                .into_any()
        },
        status_badge(badge_text)
            .tone(StatusTone::Neutral)
            .compact(true),
    ));

    let detail = if !expand_diff {
        None
    } else if file.is_binary {
        Some(
            text("二进制文件不支持行级差异预览")
                .foreground(Some(SemanticColorRole::Muted))
                .into_any(),
        )
    } else if file.hunks.is_empty() {
        Some(
            text("该文件暂无行级差异内容")
                .foreground(Some(SemanticColorRole::Muted))
                .into_any(),
        )
    } else {
        let (mapped_hunks, height) = map_diff_hunks(&file.hunks);
        let layout = if is_split {
            DiffLayout::Split
        } else {
            DiffLayout::Unified
        };
        let mut diff_view = DiffView::new(mapped_hunks)
            .review_actions(true)
            .layout(layout);
        {
            let style_layout = Arc::make_mut(&mut diff_view.style.layout);
            style_layout.width = Some(LengthSpec::Fill);
            style_layout.height = Some(LengthSpec::Px(height));
            style_layout.min_height = Some(LengthSpec::Px(120.0));
            if is_split {
                style_layout.min_width = Some(LengthSpec::Px(SPLIT_DIFF_MIN_WIDTH_PX));
            }
        }
        let diff_file_path = file.path.clone();
        let diff_widget = widget(diff_view).on_cx(move |_, event: &DiffEvent, cx| match event {
            DiffEvent::LayoutChanged { layout } => {
                let want_split = *layout == DiffLayout::Split;
                if store.diff_split_layout().get_untracked() != want_split {
                    cx.dispatch_program_all(DesktopMessage::ToggleDiffLayout);
                }
            }
            DiffEvent::HunkAccepted { hunk } => {
                if !view_staged {
                    cx.dispatch_program_all(DesktopMessage::GitStageHunk {
                        path: diff_file_path.clone(),
                        hunk_index: *hunk,
                    });
                }
            }
            DiffEvent::HunkRejected { hunk } => {
                if view_staged {
                    cx.dispatch_program_all(DesktopMessage::GitUnstageHunk {
                        path: diff_file_path.clone(),
                        hunk_index: *hunk,
                    });
                } else {
                    cx.dispatch_program_all(DesktopMessage::GitRevertHunk {
                        path: diff_file_path.clone(),
                        hunk_index: *hunk,
                    });
                }
            }
            DiffEvent::LineAccepted { hunk, .. } => {
                if !view_staged {
                    cx.dispatch_program_all(DesktopMessage::GitStageHunk {
                        path: diff_file_path.clone(),
                        hunk_index: *hunk,
                    });
                }
            }
            DiffEvent::LineRejected { hunk, .. } => {
                if view_staged {
                    cx.dispatch_program_all(DesktopMessage::GitUnstageHunk {
                        path: diff_file_path.clone(),
                        hunk_index: *hunk,
                    });
                } else {
                    cx.dispatch_program_all(DesktopMessage::GitRevertHunk {
                        path: diff_file_path.clone(),
                        hunk_index: *hunk,
                    });
                }
            }
        });

        let diff_surface = if is_split {
            let h_scroll = ScrollView::new(ScrollAxes::Horizontal)
                .label("分栏差异横向滚动")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.height = Some(LengthSpec::Px(height));
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(120.0));
                });
            widget(h_scroll).children(diff_widget).into_any()
        } else {
            diff_widget.into_any()
        };

        let hunk_actions_row = widget(
            Stack::row(space::XS)
                .wrap(true)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .with(|row| {
            for (hunk_idx, _) in file.hunks.iter().enumerate() {
                let p1 = file.path.clone();
                let p2 = file.path.clone();
                if view_staged {
                    row.add(
                        widget(
                            Button::new(format!("取消暂存块 #{}", hunk_idx + 1))
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::GitUnstageHunk {
                                path: p1.clone(),
                                hunk_index: hunk_idx,
                            });
                        }),
                    );
                } else {
                    row.add(
                        widget(
                            Button::new(format!("暂存块 #{}", hunk_idx + 1))
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::GitStageHunk {
                                path: p1.clone(),
                                hunk_index: hunk_idx,
                            });
                        }),
                    );
                    row.add(
                        widget(
                            Button::new(format!("还原块 #{}", hunk_idx + 1))
                                .kind(ButtonKind::Danger)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::GitRevertHunk {
                                path: p2.clone(),
                                hunk_index: hunk_idx,
                            });
                        }),
                    );
                }
            }
        });

        Some(
            widget(Stack::column(space::SM).min_width(LengthSpec::Px(0.0)))
                .children((hunk_actions_row, diff_surface))
                .into_any(),
        )
    };

    widget(
        Stack::column(space::SM)
            .padding_xy(space::XXL, space::XL)
            .surface(SemanticColorRole::Surface)
            .border(SemanticColorRole::BorderSoft, 1.0)
            .radius(RadiusTier::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((header, detail))
}

fn map_diff_hunks(hunks: &[DiffHunkRow]) -> (Arc<[DiffHunk]>, f32) {
    let mut total_height = 64.0_f32;
    let mapped: Vec<DiffHunk> = hunks
        .iter()
        .map(|hunk| {
            let (mut old_line, mut new_line) = parse_hunk_start(&hunk.header);
            let lines: Vec<DiffLine> = hunk
                .lines
                .iter()
                .map(|line| match line.kind.as_str() {
                    "added" => {
                        let out = DiffLine::added(new_line, line.text.as_str());
                        new_line = new_line.saturating_add(1);
                        out
                    }
                    "removed" => {
                        let out = DiffLine::removed(old_line, line.text.as_str());
                        old_line = old_line.saturating_add(1);
                        out
                    }
                    _ => {
                        let out = DiffLine::context(old_line, new_line, line.text.as_str());
                        old_line = old_line.saturating_add(1);
                        new_line = new_line.saturating_add(1);
                        out
                    }
                })
                .collect();
            total_height += 116.0 + (lines.len() as f32) * 28.0;
            DiffHunk::new(hunk.header.as_str(), lines)
        })
        .collect();
    (Arc::from(mapped), total_height.clamp(220.0, 620.0))
}

fn parse_hunk_start(header: &str) -> (u32, u32) {
    let body = header
        .strip_prefix("@@")
        .and_then(|rest| rest.split("@@").next())
        .unwrap_or("");
    let mut old_start = 1_u32;
    let mut new_start = 1_u32;
    for token in body.split_whitespace() {
        if let Some(rest) = token.strip_prefix('-') {
            if let Some(num) = parse_leading_line_number(rest) {
                old_start = num.max(1);
            }
        } else if let Some(rest) = token.strip_prefix('+')
            && let Some(num) = parse_leading_line_number(rest)
        {
            new_start = num.max(1);
        }
    }
    (old_start, new_start)
}

fn parse_leading_line_number(segment: &str) -> Option<u32> {
    let digits = segment.split(',').next()?;
    digits.parse::<u32>().ok()
}
