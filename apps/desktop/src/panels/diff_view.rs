use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, divider, dynamic, empty_state, status_badge, text, when,
    widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Button, ControlSize, DiffEvent, DiffHunk, DiffLayout, DiffLine, DiffView,
    LengthSpec, ScrollAxes, ScrollView, SemanticColorRole, Stack, StatusTone, Text,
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
            (
                store.activity_focus_id().get(),
                store.diff_files().get(),
                store.diff_split_layout().get(),
            )
        },
        move |(focus, diff_files, is_split)| {
            if diff_files.is_empty() {
                return empty_state("暂无文件变更")
                    .message(Some(Arc::from(
                        "修改项目文件或点击“刷新变更”即可查看差异。",
                    )))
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
                children.push(build_diff_file_card(store, file, expand_diff, *is_split).into_any());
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
            move || store.git_diff_truncated().get(),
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
                    let focus_path = path.clone();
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
                    ))
                })
                .gap(space::XS),
        )),
        divider(),
        widget(
            Text::new("文件变更详情")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text),
        ),
        files_detail_list,
    ));

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        toolbar,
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
) -> impl IntoView {
    let file_path = file.path.clone();
    let focus_path = file.path.clone();
    let badge_text: Arc<str> = if file.is_binary {
        Arc::from("二进制文件")
    } else {
        Arc::from(format!("{} 处变更", file.hunk_count))
    };

    let header = widget(
        Stack::bar(space::XS)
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
                Button::new("点击查看差异")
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
            .review_actions(false)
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
        let diff_widget = widget(diff_view).on_cx(move |_, event: &DiffEvent, cx| {
            if let DiffEvent::LayoutChanged { layout } = event {
                let want_split = *layout == DiffLayout::Split;
                if store.diff_split_layout().get_untracked() != want_split {
                    cx.dispatch_program_all(DesktopMessage::ToggleDiffLayout);
                }
            }
        });
        if is_split {
            let h_scroll = ScrollView::new(ScrollAxes::Horizontal)
                .label("分栏差异横向滚动")
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.height = Some(LengthSpec::Px(height));
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.min_height = Some(LengthSpec::Px(120.0));
                });
            Some(widget(h_scroll).children(diff_widget).into_any())
        } else {
            Some(diff_widget.into_any())
        }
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
    let mut total_height = 44.0_f32;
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
            total_height += 52.0 + (lines.len() as f32) * 22.0;
            DiffHunk::new(hunk.header.as_str(), lines)
        })
        .collect();
    (Arc::from(mapped), total_height.clamp(120.0, 520.0))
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
