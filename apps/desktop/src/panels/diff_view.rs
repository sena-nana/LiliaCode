use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, divider, dynamic, empty_state, status_badge, text,
    text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, DiffEvent, DiffHunk, DiffLayout, DiffLine, DiffView,
    LengthSpec, ScrollAxes, ScrollView, SemanticColorRole, Stack, StatusTone, Text, TextSubmitted,
};
use nana_ui::theme::{RadiusTier, TextWeight, TypeRole, space};

use crate::panels::vertical_fill_scroll;
use crate::store::{
    DiffFileRow, DiffHunkRow, GitStatusEntryRowStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::view::DesktopMessage;

const SPLIT_DIFF_MIN_WIDTH_PX: f32 = 920.0;

pub fn build_diff_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let toolbar = widget(
        Stack::bar(space::SM)
            .wrap(true)
            .align(AlignSpec::Center)
            .padding_xy(space::XXXL, space::LG)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        status_badge(move || {
            if store.git_is_repo().get() {
                let branch = store.git_branch().get();
                if branch.is_empty() {
                    Arc::from("分支: 游离指针")
                } else {
                    Arc::from(format!("分支: {branch}"))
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
            .value(move || store.git_status_summary().get()),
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
                    .padding_xy(space::XXXL, space::SM)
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
                    .value(move || format!("当前聚焦: {}", store.activity_focus_id().get())),
                widget(Stack::spacer()),
                widget(
                    Button::new("显示全部")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                        tab: WorkbenchTab::Diff,
                        focus_id: None,
                    });
                }),
            ))
        },
    );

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
                    "当前暂无已暂存差异；可在上方工作区状态或未暂存视图中暂存文件或变更块。"
                } else {
                    "当前暂无未暂存差异；修改项目文件或点击“刷新变更”即可查看差异。"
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

            let mut children = Vec::new();
            if focus.is_empty() && diff_files.len() > 1 {
                let hint = format!(
                    "共 {} 个变更文件，默认预览首项；点击任意文件切换详情",
                    diff_files.len()
                );
                children.push(
                    text(hint)
                        .foreground(Some(SemanticColorRole::Muted))
                        .into_any(),
                );
            }

            for (index, file) in diff_files.iter().enumerate() {
                if !focus.is_empty() && file.path != *focus {
                    continue;
                }
                let expand_diff = if focus.is_empty() { index == 0 } else { true };
                children.push(
                    build_diff_file_card(store, file, expand_diff, *is_split, *view_staged)
                        .into_any(),
                );
            }

            if !focus.is_empty() && children.is_empty() {
                return empty_state("未找到聚焦文件的差异")
                    .message(Some(Arc::from("请点击“显示全部”查看所有变更文件。")))
                    .compact(true)
                    .into_any();
            }

            widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0)))
                .children(children)
                .into_any()
        },
    );

    let body = widget(
        Stack::column(space::XL)
            .padding_xy(space::XXXL, space::XL)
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
        widget(Stack::column(space::MD).min_width(LengthSpec::Px(0.0))).children((
            widget(
                Text::new("工作区状态")
                    .role(TypeRole::Hint)
                    .weight(TextWeight::Semibold)
                    .color(SemanticColorRole::Text),
            ),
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
                    let stage_path = path.clone();
                    let unstage_path = path.clone();
                    let discard_path = path.clone();
                    let is_staged = bucket == "Staged";

                    widget(
                        Stack::bar(space::XS)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .visible(move || {
                        let focus = store.activity_focus_id().get();
                        focus.is_empty() || focus == path
                    })
                    .children((
                        status_badge(move || {
                            let bucket = entry.bucket().get();
                            match bucket.as_str() {
                                "Staged" => Arc::from("已暂存"),
                                "Unstaged" => Arc::from("未暂存"),
                                "Untracked" => Arc::from("未跟踪"),
                                _ => Arc::from(bucket),
                            }
                        })
                        .tone(move || match entry.bucket().get().as_str() {
                            "Staged" => StatusTone::Success,
                            "Unstaged" => StatusTone::Warning,
                            _ => StatusTone::Neutral,
                        })
                        .compact(true),
                        widget(
                            Button::new(entry.path().get_untracked())
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .label(entry.path())
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::OpenActivityDetail {
                                tab: WorkbenchTab::Diff,
                                focus_id: Some(focus_path.clone()),
                            });
                        }),
                        widget(Stack::spacer()),
                        if is_staged {
                            widget(
                                Button::new("取消暂存")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::GitUnstageFile(
                                    unstage_path.clone(),
                                ));
                            })
                            .into_any()
                        } else {
                            widget(Stack::row(space::XXS).shrink(0.0))
                                .children((
                                    widget(
                                        Button::new("暂存")
                                            .kind(ButtonKind::Subtle)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::GitStageFile(
                                                stage_path.clone(),
                                            ));
                                        },
                                    ),
                                    widget(
                                        Button::new("放弃")
                                            .kind(ButtonKind::Danger)
                                            .size(ControlSize::Small),
                                    )
                                    .on_cx(
                                        move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                DesktopMessage::GitDiscardFile(
                                                    discard_path.clone(),
                                                ),
                                            );
                                        },
                                    ),
                                ))
                                .into_any()
                        },
                    ))
                })
                .gap(space::XS),
        )),
        divider(),
        widget(
            Text::new("文件变更详情（支持逐块暂存 / 取消暂存 / 还原）")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text),
        ),
        files_detail_list,
    ));

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        toolbar,
        commit_bar,
        focus_banner,
        divider(),
        widget(vertical_fill_scroll("工作区变更")).children(body),
    ))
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
                if view_staged {
                    cx.dispatch_program_all(DesktopMessage::GitUnstageHunk {
                        path: diff_file_path.clone(),
                        hunk_index: *hunk,
                    });
                } else {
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
                if view_staged {
                    cx.dispatch_program_all(DesktopMessage::GitUnstageHunk {
                        path: diff_file_path.clone(),
                        hunk_index: *hunk,
                    });
                } else {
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
