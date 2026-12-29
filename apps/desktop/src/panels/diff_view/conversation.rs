//! 会话范围的变更：文件、差异、行留言与提交，见 `docs/design/v1-product-plan.md` 第 3.2、3.3 节。

use lilia_harness::{ChangeKind, ConversationChange, DiffFile, DiffLine as FileLine};
use nana_ui::runtime::{DiffLineKind, WordBreakSpec};

use super::detail::open_file_item;
use super::*;
use crate::panels::line_count;
use crate::store::{ReviewComment, files_to_commit, listed_files};

const CHOOSE_FILES: &str = "先选择要提交的文件";
const MAX_SHOWN_LINES: usize = 500;
const COMMENTS_MAX_HEIGHT_PX: f32 = 240.0;

/// The focused file, or the first one when nothing is focused.
fn shown_file<'a>(files: &'a [ConversationChange], focus: &str) -> Option<&'a ConversationChange> {
    if focus.is_empty() {
        files.first()
    } else {
        files.iter().find(|file| file.diff.path == focus)
    }
}

pub(super) fn build_conversation_changes_list(store: Store<WorkbenchStore>) -> impl IntoView {
    let changes = store.tools().changes();
    let rows = dynamic(
        move || (changes.files().get(), changes.commit_open().get()),
        move |(files, committing)| {
            let listed = listed_files(files, *committing);
            let total = files
                .iter()
                .filter(|file| file.uncommitted || !committing)
                .count();
            let unlisted = total - listed.clone().count();
            let rows: Vec<AnyView> = listed
                .map(|file| build_file_row(store, file, *committing).into_any())
                .collect();
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                rows,
                (unlisted > 0).then(|| {
                    widget(
                        Text::new(format!("还有 {unlisted} 个文件未列出"))
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted),
                    )
                }),
            ))
        },
    );
    widget(ScrollView::fill(ScrollAxes::Vertical).label("变更文件列表")).children(rows)
}

fn build_file_row(
    store: Store<WorkbenchStore>,
    file: &ConversationChange,
    committing: bool,
) -> impl IntoView {
    let changes = store.tools().changes();
    let path = file.diff.path.clone();
    let display = display_path(&path, false);
    let mut path_style = NodeStyle::default();
    path_style.layout_mut().pointer_events = Some(PointerEventsSpec::None);

    let leading = if committing && file.uncommitted {
        let toggled = path.clone();
        let checked = path.clone();
        widget(IconButton::tool(
            tabler::SQUARE_CHECK,
            format!("提交 {display}"),
        ))
        .flex_shrink(0.0)
        .bind(move |button| {
            let excluded = changes.commit_excluded().get().contains(&checked);
            button.icon = if excluded {
                tabler::SQUARE
            } else {
                tabler::SQUARE_CHECK
            };
        })
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(CodingMsg::ToggleCommitFile(
                toggled.clone(),
            )));
        })
        .into_any()
    } else {
        let (mark, color) = match file.kind {
            ChangeKind::Added => ("A", SemanticColorRole::Success),
            ChangeKind::Modified => ("M", SemanticColorRole::Warning),
            ChangeKind::Deleted => ("D", SemanticColorRole::Danger),
        };
        widget(
            Text::new(mark)
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(color)
                .nowrap(true),
        )
        .flex_shrink(0.0)
        .into_any()
    };

    let commented = path.clone();
    let count = move || {
        changes
            .comments()
            .get()
            .iter()
            .filter(|comment| comment.path == commented)
            .count()
    };
    let has_comments = count.clone();
    let trailing = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .shrink(0.0),
    )
    .children((
        file.shared.then(|| {
            status_badge("多会话")
                .tone(StatusTone::Warning)
                .compact(true)
        }),
        when(
            move || has_comments() > 0,
            move || {
                let count = count.clone();
                status_badge(move || Arc::<str>::from(format!("{} 条留言", count())))
                    .tone(StatusTone::Info)
                    .compact(true)
            },
        ),
        line_count(format!("+{}", file.added_lines), SemanticColorRole::Success),
        line_count(
            format!("-{}", file.removed_lines),
            SemanticColorRole::Danger,
        ),
    ));

    let shell = store.shell();
    let own_path = path.clone();
    let target = format!("{}{path}", target_ids::DIFF_CHANGE_PREFIX);
    bind_target_dynamic(
        widget(
            ListItem::new(display.clone())
                .size(ControlSize::Small)
                .with_tooltip(display.clone()),
        )
        .leading(leading)
        .content(
            widget(PathText::new(display).style(path_style))
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
        )
        .trailing(trailing)
        .bind(move |item| {
            let focus = shell.activity_focus_id().get();
            item.selected = shown_file(&changes.files().get(), &focus)
                .is_some_and(|shown| shown.diff.path == own_path);
        })
        .on_cx(move |_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(ShellMsg::OpenActivityDetail {
                tab: WorkbenchTab::Diff,
                focus_id: Some(path.clone()),
            }));
        }),
        target,
    )
}

pub(super) fn build_conversation_changes_detail(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let changes = store.tools().changes();
    let detail = dynamic(
        move || {
            (
                (changes.loaded().get(), changes.load_error().get()),
                changes.files().get(),
                shell.activity_focus_id().get(),
                shell.diff_split_layout().get(),
                changes.full_path().get(),
                changes.view().get(),
            )
        },
        move |((loaded, error), files, focus, is_split, full_path, view)| {
            if !error.is_empty() {
                return empty_state("无法读取变更")
                    .message(Some(Arc::from(error.as_str())))
                    .compact(true)
                    .into_any();
            }
            if !*loaded {
                return empty_state("正在读取变更").compact(true).into_any();
            }
            if files.is_empty() {
                return empty_state(if *view == ChangeView::LastTurn {
                    "上一轮没有修改文件"
                } else {
                    "本会话没有修改文件"
                })
                .compact(true)
                .into_any();
            }
            let Some(file) = shown_file(files, focus) else {
                return empty_state("该文件在此范围内没有变更")
                    .compact(true)
                    .into_any();
            };
            build_file_detail(store, file, *is_split, *full_path == file.diff.path).into_any()
        },
    )
    .grow();

    widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Sm)
            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || changes.incomplete().get(),
            || {
                callout(
                    tabler::ALERT_TRIANGLE,
                    StatusTone::Warning,
                    "部分文件过大或过多，未列出",
                )
                .quiet()
            },
        ),
        detail,
        build_comments(store),
    ))
}

fn build_file_detail(
    store: Store<WorkbenchStore>,
    file: &ConversationChange,
    is_split: bool,
    full: bool,
) -> impl IntoView {
    let path = file.diff.path.clone();
    let title = if file.kind == ChangeKind::Deleted {
        widget(PathText::new(display_path(&path, false)))
            .flex_shrink(1.0)
            .min_width(LengthSpec::Px(0.0))
            .into_any()
    } else {
        open_file_item(&path).into_any()
    };
    let limit = if full { usize::MAX } else { MAX_SHOWN_LINES };
    let (hunks, truncated) = shown_hunks(&file.diff, limit);

    let body = if file.diff.is_binary {
        empty_state("二进制文件不支持行级差异预览")
            .compact(true)
            .into_any()
    } else if hunks.is_empty() {
        empty_state("该文件没有可显示的内容")
            .compact(true)
            .into_any()
    } else {
        let mut diff_view = DiffView::new(hunks.clone())
            .review_actions(DiffReviewActions::HunkAndLine)
            .accept_label("留言")
            .allow_reject(false)
            .line_actions_on_hover(true)
            .layout(if is_split {
                DiffLayout::Split
            } else {
                DiffLayout::Unified
            });
        {
            let layout = diff_view.style.layout_mut();
            layout.flex_grow = Some(1.0);
            layout.flex_shrink = Some(1.0);
        }
        let commented = path.clone();
        bind_target(
            widget(diff_view).on_cx(move |_, event: &DiffEvent, cx| {
                let line = match event {
                    DiffEvent::LineAccepted { hunk, line } => {
                        (*line < hunks[*hunk].lines.len()).then_some((*hunk, *line))
                    }
                    DiffEvent::HunkAccepted { hunk } => hunks[*hunk]
                        .lines
                        .iter()
                        .position(|line| line.kind != DiffLineKind::Context)
                        .map(|line| (*hunk, line)),
                    DiffEvent::LayoutChanged { layout } => {
                        let want_split = *layout == DiffLayout::Split;
                        if store.shell().diff_split_layout().get_untracked() != want_split {
                            cx.dispatch_program_all(DesktopMessage::from(
                                ShellMsg::ToggleDiffLayout,
                            ));
                        }
                        None
                    }
                    DiffEvent::HunkRejected { .. } | DiffEvent::LineRejected { .. } => None,
                };
                if let Some((hunk, line)) = line {
                    cx.dispatch_program_all(DesktopMessage::from(CodingMsg::EditReviewComment(
                        comment_on(&commented, &hunks[hunk].lines, line),
                    )));
                }
            }),
            target_ids::DIFF_VIEW,
        )
        .into_any()
    };

    widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        title,
        file.shared.then(|| {
            callout(
                tabler::ALERT_TRIANGLE,
                StatusTone::Warning,
                "其他会话也修改过这个文件，下面的差异可能包含它们的改动",
            )
            .quiet()
        }),
        truncated.then(|| {
            callout(
                tabler::ALERT_TRIANGLE,
                StatusTone::Warning,
                "变更内容较长，已截断显示",
            )
            .trailing(bind_target(
                widget(
                    Button::new("加载完整差异")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small),
                )
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(CodingMsg::ShowFullChange(
                        path.clone(),
                    )));
                }),
                target_ids::DIFF_CHANGE_FULL,
            ))
        }),
        body,
    ))
}

fn shown_hunks(file: &DiffFile, limit: usize) -> (Arc<[DiffHunk]>, bool) {
    let total: usize = file.hunks.iter().map(|hunk| hunk.lines.len()).sum();
    let mut left = limit;
    let mut hunks = Vec::new();
    for hunk in &file.hunks {
        if left == 0 {
            break;
        }
        let (mut old, mut new) = (hunk.old_start as u32, hunk.new_start as u32);
        let lines: Vec<DiffLine> = hunk
            .lines
            .iter()
            .take(left)
            .map(|line| match line {
                FileLine::Context(text) => {
                    (old, new) = (old + 1, new + 1);
                    DiffLine::context(old - 1, new - 1, text.as_str())
                }
                FileLine::Added(text) => {
                    new += 1;
                    DiffLine::added(new - 1, text.as_str())
                }
                FileLine::Removed(text) => {
                    old += 1;
                    DiffLine::removed(old - 1, text.as_str())
                }
            })
            .collect();
        left -= lines.len();
        hunks.push(DiffHunk::new(hunk.header.as_str(), lines));
    }
    (Arc::from(hunks), total > limit)
}

fn comment_on(path: &str, lines: &[DiffLine], at: usize) -> ReviewComment {
    let line = &lines[at];
    let removed = line.kind == DiffLineKind::Removed;
    let beside =
        |line: Option<&DiffLine>| line.filter(|_| !removed).map(|line| line.text.to_string());
    let current = |line: &&DiffLine| line.kind != DiffLineKind::Removed;
    ReviewComment {
        id: String::new(),
        path: path.to_owned(),
        line: line.new_number.or(line.old_number).unwrap_or_default(),
        removed,
        quote: line.text.to_string(),
        body: String::new(),
        moved: false,
        before: beside(lines[..at].iter().rev().find(current)),
        after: beside(lines[at + 1..].iter().find(current)),
    }
}

/// Comments on the shown file, and those whose file is no longer listed.
fn build_comments(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let changes = store.tools().changes();
    let visible = move || -> Vec<(ReviewComment, bool)> {
        let files = changes.files().get();
        let focus = shell.activity_focus_id().get();
        let shown = shown_file(&files, &focus).map(|file| file.diff.path.as_str());
        changes
            .comments()
            .get()
            .into_iter()
            .filter_map(|comment| {
                let listed = files.iter().any(|file| file.diff.path == comment.path);
                (shown == Some(comment.path.as_str()) || !listed).then_some((comment, listed))
            })
            .collect()
    };
    let editor = dynamic(
        move || changes.editing().get(),
        move |editing| {
            editing
                .as_ref()
                .map(|comment| build_comment_editor(store, comment))
        },
    );
    let cards = dynamic(
        move || (visible(), changes.editing().get().map(|comment| comment.id)),
        move |(comments, editing)| {
            let cards: Vec<AnyView> = comments
                .iter()
                .filter(|(comment, _)| editing.as_ref() != Some(&comment.id))
                .map(|(comment, listed)| build_comment_card(comment, !listed).into_any())
                .collect();
            widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(cards)
        },
    );
    widget(
        ScrollView::new(ScrollAxes::Vertical)
            .label("留言")
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.max_height = Some(LengthSpec::Px(COMMENTS_MAX_HEIGHT_PX));
                layout.flex_shrink = Some(0.0);
            }),
    )
    .children(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xs)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((editor, cards)),
    )
}

fn comment_card() -> nana_ui::runtime::Card {
    let mut card = surface_item_card(SpacingStep::Xs);
    card.style = card.style.padding_step(SpacingStep::Md, SpacingStep::Sm);
    card
}

fn quoted_line(comment: &ReviewComment) -> impl IntoView + use<> {
    widget(
        Text::new(comment.quote.trim())
            .role(TypeRole::Meta)
            .color(SemanticColorRole::Muted)
            .truncating(),
    )
    .flex_shrink(1.0)
    .min_width(LengthSpec::Px(0.0))
}

fn build_comment_card(comment: &ReviewComment, name_file: bool) -> impl IntoView {
    let place = if comment.removed {
        format!("原第 {} 行", comment.line)
    } else {
        format!("第 {} 行", comment.line)
    };
    let mut body = Text::new(comment.body.as_str()).role(TypeRole::Body);
    body.style.layout_mut().text_ext.word_break = Some(WordBreakSpec::BreakWord);
    let file = name_file.then(|| {
        let mut path = Text::new(display_path(&comment.path, false))
            .role(TypeRole::Hint)
            .color(SemanticColorRole::Muted);
        path.style.layout_mut().text_ext.word_break = Some(WordBreakSpec::BreakWord);
        widget(path).min_width(LengthSpec::Px(0.0))
    });
    let edited = comment.clone();
    let deleted = comment.id.clone();
    widget(comment_card()).children((
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Start)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(body)
                .flex_grow(1.0)
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
            bind_target_dynamic(
                widget(IconButton::tool(tabler::PENCIL, "编辑留言"))
                    .flex_shrink(0.0)
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::EditReviewComment(edited.clone()),
                        ));
                    }),
                format!("{}{}", target_ids::DIFF_COMMENT_EDIT_PREFIX, comment.id),
            ),
            bind_target_dynamic(
                widget(IconButton::tool(tabler::X, "删除留言"))
                    .flex_shrink(0.0)
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::DeleteReviewComment(deleted.clone()),
                        ));
                    }),
                format!("{}{}", target_ids::DIFF_COMMENT_DELETE_PREFIX, comment.id),
            ),
        )),
        file,
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Text::new(place)
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted)
                    .nowrap(true),
            )
            .flex_shrink(0.0),
            comment.moved.then(|| {
                status_badge("位置已变化")
                    .tone(StatusTone::Warning)
                    .compact(true)
            }),
            quoted_line(comment),
        )),
    ))
}

fn build_comment_editor(
    store: Store<WorkbenchStore>,
    comment: &ReviewComment,
) -> impl IntoView + use<> {
    let draft = store.tools().changes().draft_body();
    let mut input = TextArea::new(draft.get_untracked())
        .accessible_name("留言内容")
        .placeholder("说明这一行需要怎样修改");
    {
        let layout = input.style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.theme.min_height =
            Some(ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(1.6));
        layout.theme.max_height =
            Some(ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(3.0));
    }
    widget(comment_card()).children((
        quoted_line(comment),
        bind_target(widget(input).model(draft), target_ids::DIFF_COMMENT_INPUT),
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingRole::Buttons)
                .align(AlignSpec::Center),
        )
        .children((
            widget(Stack::spacer()),
            bind_target(
                widget(
                    Button::new("取消")
                        .kind(ButtonKind::Text)
                        .size(ControlSize::Small),
                )
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(CodingMsg::CancelReviewComment));
                }),
                target_ids::DIFF_COMMENT_CANCEL,
            ),
            bind_target(
                widget(
                    Button::new("保存留言")
                        .kind(ButtonKind::Primary)
                        .size(ControlSize::Small),
                )
                .disabled(move || draft.get().trim().is_empty())
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(CodingMsg::SaveReviewComment));
                }),
                target_ids::DIFF_COMMENT_SAVE,
            ),
        )),
    ))
}

pub(super) fn build_conversation_changes_footer(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let changes = tools.changes();
    let chosen =
        move || files_to_commit(&changes.files().get(), &changes.commit_excluded().get()).len();
    let commit_blocked = move || {
        if chosen() == 0 {
            return Arc::from(CHOOSE_FILES);
        }
        let message = tools.git().draft_commit_message().get();
        reason_when(message.trim().is_empty(), NAME_COMMIT)
    };
    let form = when(
        move || changes.commit_open().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                bind_target(
                    text_input()
                        .label("提交说明")
                        .placeholder("输入提交说明")
                        .model(tools.git().draft_commit_message())
                        .on_cx(|_, _: &TextSubmitted, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::CommitConversationFiles,
                            ));
                        }),
                    target_ids::DIFF_COMMIT_INPUT,
                )
                .flex_grow(1.0)
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
                bind_target(
                    widget(IconButton::tool(tabler::SPARKLES, "AI 生成提交信息"))
                        .disabled(move || {
                            tools.git().git_commit_generating().get() || chosen() == 0
                        })
                        .disabled_reason(move || reason_when(chosen() == 0, CHOOSE_FILES))
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::GitGenerateCommitMessage,
                            ));
                        }),
                    target_ids::DIFF_COMMIT_AI_GEN,
                ),
            ))
        },
    );
    let actions = widget(
        Stack::bar(0.0)
            .wrap(true)
            .gap_step(SpacingRole::Buttons)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || !changes.comments().get().is_empty(),
            move || {
                bind_target(
                    widget(
                        Button::new("发送留言")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small)
                            .icon(tabler::MESSAGE),
                    )
                    .label(move || format!("发送 {} 条留言", changes.comments().get().len()))
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::SendReviewComments,
                        ));
                    }),
                    target_ids::DIFF_COMMENTS_SEND,
                )
            },
        ),
        when(
            move || changes.commit_open().get(),
            move || {
                widget(trailing_controls()).children((
                    bind_target(
                        widget(
                            Button::new("取消")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::ToggleConversationCommit,
                            ));
                        }),
                        target_ids::DIFF_CHANGES_COMMIT_TOGGLE,
                    ),
                    bind_target(
                        widget(
                            Button::new("提交")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small)
                                .icon(tabler::GIT_COMMIT),
                        )
                        .label(move || format!("提交 {} 个文件", chosen()))
                        .disabled(move || !commit_blocked().is_empty())
                        .disabled_reason(commit_blocked)
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::CommitConversationFiles,
                            ));
                        }),
                        target_ids::DIFF_COMMIT_SUBMIT,
                    ),
                ))
            },
        ),
        when(
            move || !changes.commit_open().get() && chosen() > 0,
            move || {
                widget(trailing_controls()).children(bind_target(
                    widget(
                        Button::new("提交文件")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small)
                            .icon(tabler::GIT_COMMIT),
                    )
                    .label(move || format!("提交 {} 个文件…", chosen()))
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ToggleConversationCommit,
                        ));
                    }),
                    target_ids::DIFF_CHANGES_COMMIT_TOGGLE,
                ))
            },
        ),
    ));
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((form, actions))
}
