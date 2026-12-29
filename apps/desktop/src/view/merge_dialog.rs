use std::sync::Arc;

use lilia_harness::{CheckOutcome, MergeOverview, PullRequestSupport};
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, button, callout, dynamic, status_badge,
    text_input, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, Checkbox, Dialog, DialogToggled, IconButton, IconGlyph, JustifySpec,
    LengthSpec, ListItem, ListItemRole, PointerEventsSpec, ScrollAxes, ScrollView,
    SemanticColorRole, Spinner, Stack, StatusTone, Text, TextArea, ToggleChanged,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TypeRole, type_scale};
use nana_ui::{ButtonKind, DialogSize};

use crate::app::{ignored_files_note, unsaved_files_note};
use crate::messages::{DesktopMessage, WorkplaceMsg};
use crate::panels::{line_count, nowrap_text, truncating_text};
use crate::store::{
    ConversationStoreStoreFields, MergeStoreStoreFields, MergeTarget, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkplaceStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

const FILES_MAX_HEIGHT_PX: f32 = 168.0;

fn body_column() -> Stack {
    Stack::column(0.0)
        .gap_step(SpacingStep::Md)
        .width(LengthSpec::Fill)
        .min_width(LengthSpec::Px(0.0))
}

fn action_row(action: impl IntoView) -> impl IntoView {
    widget(Stack::row(0.0).gap_step(SpacingRole::Buttons)).children(action)
}

fn head(overview: &MergeOverview) -> impl IntoView + use<> {
    let tests = overview.tests.map(|outcome| match outcome {
        CheckOutcome::Passed => ("测试通过", StatusTone::Success),
        CheckOutcome::Failed => ("测试失败", StatusTone::Danger),
        CheckOutcome::Unfinished => ("测试未完成", StatusTone::Warning),
        CheckOutcome::Unknown => ("测试结果不明", StatusTone::Neutral),
    });
    let conflicts = match &overview.preflight {
        Ok(preflight) if preflight.conflicts.is_empty() => Some(("没有冲突", StatusTone::Success)),
        Ok(_) => Some(("有冲突", StatusTone::Danger)),
        Err(_) => None,
    };
    let badge = |(label, tone)| status_badge(label).tone(tone).compact(true);
    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            IconGlyph::new(tabler::GIT_BRANCH)
                .size_role(TypeRole::Body)
                .role(SemanticColorRole::Muted)
                .decorative(),
        ),
        truncating_text(overview.branch.clone()),
        widget(
            IconGlyph::new(tabler::ARROW_RIGHT)
                .size_role(TypeRole::Hint)
                .role(SemanticColorRole::Muted)
                .decorative(),
        ),
        nowrap_text(overview.base_branch.clone()),
        widget(Stack::spacer()),
        tests.map(badge),
        conflicts.map(badge),
    ))
}

fn files(overview: &MergeOverview) -> impl IntoView + use<> {
    let rows: Vec<AnyView> = overview
        .files
        .iter()
        .map(|file| {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    IconGlyph::new(tabler::FILE)
                        .size_role(TypeRole::Hint)
                        .role(SemanticColorRole::Muted)
                        .decorative(),
                ),
                truncating_text(file.path.clone()),
                widget(Stack::spacer()),
                line_count(format!("+{}", file.added_lines), SemanticColorRole::Success),
                line_count(
                    format!("-{}", file.removed_lines),
                    SemanticColorRole::Danger,
                ),
            ))
            .into_any()
        })
        .collect();
    widget(
        ScrollView::new(ScrollAxes::Vertical)
            .label("将合入的文件")
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.max_height = Some(LengthSpec::Px(FILES_MAX_HEIGHT_PX));
            }),
    )
    .children(
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xs)
                .padding_step(SpacingStep::Md, SpacingStep::Sm)
                .surface(SemanticColorRole::Subtle)
                .radius(RadiusTier::Sm)
                .width(LengthSpec::Fill)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children(rows),
    )
}

/// What has to be settled before the branch can be merged.
fn blockers(overview: &MergeOverview) -> AnyView {
    if !overview.uncommitted_files.is_empty() {
        return callout(
            tabler::ALERT_TRIANGLE,
            StatusTone::Warning,
            format!(
                "还有 {} 个文件没有提交，先提交再合入。",
                overview.uncommitted_files.len()
            ),
        )
        .actions(action_row(bind_target(
            button("去提交")
                .kind(ButtonKind::Subtle)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(WorkplaceMsg::CommitBeforeMerge));
                }),
            target_ids::MERGE_COMMIT_FIRST,
        )))
        .into_any();
    }
    let preflight = match &overview.preflight {
        Ok(preflight) => preflight,
        Err(reason) => {
            return callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, reason.clone()).into_any();
        }
    };
    if !preflight.conflicts.is_empty() {
        return callout(
            tabler::ALERT_TRIANGLE,
            StatusTone::Danger,
            format!(
                "这些文件与 {} 冲突：{}",
                overview.base_branch,
                preflight.conflicts.join("、")
            ),
        )
        .actions(action_row(bind_target(
            button("让会话处理冲突")
                .kind(ButtonKind::Subtle)
                .on_cx(|_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(
                        WorkplaceMsg::DraftConflictPrompt,
                    ));
                }),
            target_ids::MERGE_RESOLVE_CONFLICTS,
        )))
        .into_any();
    }
    if !preflight.blocking_files.is_empty() {
        return callout(
            tabler::ALERT_TRIANGLE,
            StatusTone::Warning,
            format!(
                "当前目录中这些文件有未提交的改动，合入会覆盖它们：{}",
                preflight.blocking_files.join("、")
            ),
        )
        .into_any();
    }
    if preflight.pending_commits == 0 {
        return callout(
            tabler::INFO_CIRCLE,
            StatusTone::Info,
            format!("没有需要合入 {} 的提交。", overview.base_branch),
        )
        .into_any();
    }
    ().into_any()
}

fn changed_hooks_note(overview: &MergeOverview) -> Option<String> {
    let hooks = &overview.preflight.as_ref().ok()?.changed_hooks;
    let first = hooks.first()?;
    let more = match hooks.len() {
        1 => String::new(),
        count => format!(" 等 {count} 个文件"),
    };
    Some(format!("这次合并改动了 {first}{more}，合并时会运行新版本"))
}

fn option(
    store: Store<WorkbenchStore>,
    target: MergeTarget,
    title: String,
    detail: String,
    id: &'static str,
) -> impl IntoView {
    let merge = store.conversation().workplace().merge();
    let chosen = move || merge.target().get() == target;
    let content = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Start)
            .padding_step(SpacingStep::Xs, SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0))
            .with_layout(|layout| layout.pointer_events = Some(PointerEventsSpec::None)),
    )
    .children((
        widget(
            IconGlyph::new(tabler::CIRCLE)
                .size_role(TypeRole::Body)
                .decorative(),
        )
        .bind(move |glyph| {
            let (icon, role) = if chosen() {
                (tabler::CIRCLE_DOT, SemanticColorRole::Accent)
            } else {
                (tabler::CIRCLE, SemanticColorRole::Muted)
            };
            *glyph = IconGlyph::new(icon)
                .size_role(TypeRole::Body)
                .role(role)
                .decorative();
        }),
        widget(
            Stack::column(0.0)
                .gap_step(SpacingStep::Xxs)
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            truncating_text(title).foreground(Some(SemanticColorRole::Text)),
            widget(
                Text::new(detail)
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Muted),
            ),
        )),
    ));
    let mut item = ListItem::new("")
        .role(ListItemRole::Button)
        .auto_height(true);
    {
        item.style.set_radius(Some(RadiusTier::Sm));
        let layout = item.style.layout_mut();
        layout.width = Some(LengthSpec::Fill);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.border_width = Some(HAIRLINE);
    }
    bind_target(
        widget(item)
            .content(content)
            .bind(move |row| {
                row.selected = chosen();
                row.style.set_border(Some(if chosen() {
                    SemanticColorRole::Accent
                } else {
                    SemanticColorRole::BorderSoft
                }));
            })
            .on_cx(move |_, _: &Activate, cx| {
                cx.dispatch_program_all(DesktopMessage::from(WorkplaceMsg::SetMergeTarget(target)));
            }),
        id,
    )
}

fn options(store: Store<WorkbenchStore>, overview: &MergeOverview) -> impl IntoView + use<> {
    let merge = store.conversation().workplace().merge();
    // What was chosen stays in sight while it is unclear whether it is still possible.
    let offers_pull_request = merge.target().get_untracked() == MergeTarget::PullRequest
        || matches!(
            overview.pull_request,
            Some(PullRequestSupport::Available { .. })
        );
    let publish = overview.remote.as_ref().map(|remote| {
        (
            offers_pull_request.then(|| {
                option(
                    store,
                    MergeTarget::PullRequest,
                    String::from("推送并创建 PR"),
                    format!("推送 {} 分支，在 GitHub 上继续审阅", overview.branch),
                    target_ids::MERGE_TARGET_PULL_REQUEST,
                )
            }),
            option(
                store,
                MergeTarget::Push,
                String::from("只推送分支"),
                format!("把 {} 推送到 {remote}", overview.branch),
                target_ids::MERGE_TARGET_PUSH,
            ),
        )
    });
    let note = move || merge.get().publish_note().unwrap_or_default();
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        option(
            store,
            MergeTarget::BaseBranch,
            format!("合入 {}", overview.base_branch),
            String::from("在本机合并，不推送到远端"),
            target_ids::MERGE_TARGET_BASE,
        ),
        publish,
        when(
            move || !note().is_empty(),
            move || callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, note),
        ),
        (overview.unpublished_base_commits > 0).then(|| {
            let carried = format!(
                "{} 上还有 {} 个没有推送的提交，会一起推送。",
                overview.base_branch, overview.unpublished_base_commits
            );
            when(
                move || merge.target().get() != MergeTarget::BaseBranch,
                move || callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, carried.clone()),
            )
        }),
        when(
            move || merge.target().get() == MergeTarget::PullRequest,
            move || {
                let mut text = TextArea::new(merge.pull_request_text().get_untracked())
                    .accessible_name("PR 说明")
                    .auto_grow(3, 8);
                {
                    let layout = text.style.layout_mut();
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                }
                (
                    field(
                        "标题",
                        bind_target(
                            text_input()
                                .label("PR 标题")
                                .model(merge.pull_request_title()),
                            target_ids::MERGE_PULL_REQUEST_TITLE,
                        ),
                    ),
                    field(
                        "说明",
                        bind_target(
                            widget(text).model(merge.pull_request_text()),
                            target_ids::MERGE_PULL_REQUEST_TEXT,
                        ),
                    ),
                )
            },
        ),
    ))
}

fn field(label: &'static str, input: impl IntoView) -> impl IntoView {
    widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .width(LengthSpec::Fill)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new(label)
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted),
        ),
        input,
    ))
}

fn confirm_label(target: MergeTarget, overview: Option<&MergeOverview>) -> String {
    match (target, overview) {
        (MergeTarget::BaseBranch, Some(overview)) => format!("合入 {}", overview.base_branch),
        (MergeTarget::BaseBranch, None) => String::from("合入"),
        (MergeTarget::PullRequest, _) => String::from("创建 PR"),
        (MergeTarget::Push, _) => String::from("推送分支"),
    }
}

pub(super) fn build_merge_dialog(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let merge = store.conversation().workplace().merge();
    let error = when(
        move || !merge.error().get().is_empty(),
        move || {
            callout(tabler::ALERT_TRIANGLE, StatusTone::Danger, move || {
                merge.error().get()
            })
        },
    );
    let content = dynamic(
        move || (merge.overview().get(), !merge.error().get().is_empty()),
        move |(overview, failed)| match overview {
            None if *failed => ().into_any(),
            None => widget(
                Stack::row(0.0)
                    .gap_step(SpacingStep::Xs)
                    .align(AlignSpec::Center),
            )
            .children((
                widget(
                    Spinner::new("检查能否合入")
                        .label_visible(false)
                        .size(type_scale::HINT),
                ),
                widget(
                    Text::new("正在检查能否合入…")
                        .role(TypeRole::Hint)
                        .color(SemanticColorRole::Muted),
                ),
            ))
            .into_any(),
            Some(overview) => {
                let ignored = ignored_files_note(&overview.ignored_files).unwrap_or_default();
                let lost = move || {
                    let unsaved = merge
                        .remove_worktree()
                        .get()
                        .then(|| unsaved_files_note(&merge.unsaved_files().get()))
                        .flatten();
                    format!("{ignored}{}", unsaved.unwrap_or_default())
                };
                let shown = lost.clone();
                widget(body_column())
                    .children((
                        head(overview),
                        (!overview.files.is_empty()).then(|| files(overview)),
                        blockers(overview),
                        options(store, overview),
                        changed_hooks_note(overview).map(|note| {
                            when(
                                move || merge.target().get() == MergeTarget::BaseBranch,
                                move || {
                                    widget(
                                        Text::new(note.clone())
                                            .role(TypeRole::Hint)
                                            .color(SemanticColorRole::Muted),
                                    )
                                },
                            )
                        }),
                        bind_target(
                            widget(Checkbox::new("完成后删除工作树，保留会话记录", false))
                                .checked(move || merge.remove_worktree().get())
                                .on_cx(|_, event: &ToggleChanged, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        WorkplaceMsg::SetMergeRemovesWorktree(event.checked),
                                    ));
                                }),
                            target_ids::MERGE_REMOVE_WORKTREE,
                        ),
                        when(
                            move || !shown().is_empty(),
                            move || {
                                widget(
                                    Text::new("")
                                        .role(TypeRole::Hint)
                                        .color(SemanticColorRole::Muted),
                                )
                                .value(lost.clone())
                            },
                        ),
                    ))
                    .into_any()
            }
        },
    );
    bind_target(
        widget(Dialog::new("合入").size(DialogSize::Medium))
            .entity_ref(dialog_ref)
            .open(move || merge.open().get())
            .bind(move |dialog| {
                dialog.title = Arc::from(format!("合入“{}”", merge.title().get()));
            })
            .body(widget(body_column()).children((error, content)))
            .close_action(widget(IconButton::tool(tabler::X, "取消")).on_cx(
                |_, _: &Activate, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(WorkplaceMsg::CloseMerge));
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
                        button("取消")
                            .kind(ButtonKind::Ghost)
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    WorkplaceMsg::CloseMerge,
                                ));
                            }),
                        target_ids::MERGE_CANCEL,
                    ),
                    bind_target(
                        button(move || {
                            confirm_label(merge.target().get(), merge.overview().get().as_deref())
                        })
                        .kind(ButtonKind::Primary)
                        .disabled(move || !merge.get().can_confirm())
                        .disabled_reason(move || {
                            Arc::from(merge.get().confirm_blocked().unwrap_or_default())
                        })
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                WorkplaceMsg::ConfirmMerge,
                            ));
                        }),
                        target_ids::MERGE_CONFIRM,
                    ),
                )),
            )
            .on_cx(move |_, toggled: &DialogToggled, cx| {
                if !toggled.open && merge.open().get_untracked() {
                    cx.dispatch_program_all(DesktopMessage::from(WorkplaceMsg::CloseMerge));
                }
            }),
        target_ids::MERGE_DIALOG,
    )
}
