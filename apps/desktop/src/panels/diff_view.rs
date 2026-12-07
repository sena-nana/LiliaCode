use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    IntoView, Store, StoreList, StorePath, callout, divider, dynamic, empty_state, segmented,
    segmented_option, status_badge, text_input, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, Card, Checkbox, ControlSize,
    DiffEvent, DiffHunk, DiffLayout, DiffLine, DiffReviewActions, DiffView, IconButton, LengthSpec,
    ListItem, ListItemRole, NodeStyle, PathText, PointerEventsSpec, PopoverPlacement,
    SegmentedOptionChosen, Select, SelectChanged, SelectOption, SemanticColorRole, SplitPane,
    SplitPaneModel, Stack, StatusTone, Text, TextArea, TextSubmitted, ToggleChanged,
};
use nana_ui::theme::{
    RadiusTier, SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole,
};
use nana_ui::{ButtonKind, CardKind, SplitAxis};

use crate::messages::{CodingMsg, DesktopMessage, PendingConfirmAction, ShellMsg};
use crate::panels::{outlined_item_card, vertical_fill_scroll};
use crate::store::{
    DiffFileRow, DiffHunkRow, GitBranchDetailRowStoreFields, GitConflictEntryRowStoreFields,
    GitLogEntryRowStoreFields, GitRemoteBranchRowStoreFields, GitStashEntryRowStoreFields,
    GitStatusEntryRowStoreFields, GitWorktreeRowStoreFields, ShellStoreStoreFields,
    ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields, WorkbenchTab,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

const WIDE_DIFF_THRESHOLD_PX: u32 = 580;
const WIDE_DIFF_LIST_WIDTH_PX: f32 = 248.0;
const COMPACT_DIFF_LIST_HEIGHT_PX: f32 = 176.0;
const BRANCH_SELECT_MAX_WIDTH_PX: f32 = 148.0;

pub fn build_diff_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let branch_control = dynamic(
        move || {
            (
                tools.git_is_repo().get(),
                tools.git_branch().get(),
                tools.git_branches().get(),
            )
        },
        move |(is_repo, current_branch, branches)| {
            if !*is_repo {
                return status_badge(Arc::<str>::from("未关联代码仓库"))
                    .tone(StatusTone::Neutral)
                    .compact(true)
                    .into_any();
            }

            let mut branch_names = branches.clone();
            if !current_branch.is_empty() && !branch_names.iter().any(|b| b == current_branch) {
                branch_names.insert(0, current_branch.clone());
            }
            let options: Vec<SelectOption> = branch_names
                .iter()
                .map(|name| SelectOption::new(name.clone(), name.clone()))
                .collect();
            let active_branch = current_branch.clone();
            let selected_opt =
                (!current_branch.is_empty()).then(|| Arc::from(current_branch.as_str()));

            let branch_select = if options.is_empty() {
                status_badge(Arc::<str>::from("游离指针"))
                    .tone(StatusTone::Info)
                    .compact(true)
                    .into_any()
            } else {
                let mut select_widget = Select::new(selected_opt)
                    .label("切换分支")
                    .placeholder("游离指针")
                    .size(ControlSize::Small)
                    .fit_options(true)
                    .options(options);
                {
                    let layout = select_widget.style.layout_mut();
                    layout.width = Some(LengthSpec::Shrink);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.max_width = Some(LengthSpec::Px(BRANCH_SELECT_MAX_WIDTH_PX));
                    layout.flex_shrink = Some(1.0);
                    layout.allow_shrink = true;
                }
                bind_target(
                    widget(select_widget).on_cx(move |_, ev: &SelectChanged, cx| {
                        let target = ev.value.to_string();
                        if !target.trim().is_empty() && target != active_branch {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::GitCheckoutBranch(target),
                            ));
                        }
                    }),
                    target_ids::DIFF_BRANCH_SELECT,
                )
                .into_any()
            };

            let ahead_behind_pill = when(
                move || tools.git_is_repo().get(),
                move || {
                    bind_target(
                        status_badge(move || {
                            let upstream = tools.git_upstream().get();
                            let ahead = tools.git_ahead().get();
                            let behind = tools.git_behind().get();
                            if upstream.is_empty() {
                                Arc::<str>::from("无上游")
                            } else if ahead == 0 && behind == 0 {
                                Arc::<str>::from("已同步")
                            } else {
                                Arc::<str>::from(format!("↑{ahead} ↓{behind}"))
                            }
                        })
                        .tone(move || {
                            if tools.git_upstream().get().is_empty() {
                                StatusTone::Neutral
                            } else if tools.git_ahead().get() > 0 || tools.git_behind().get() > 0 {
                                StatusTone::Info
                            } else {
                                StatusTone::Success
                            }
                        })
                        .compact(true),
                        target_ids::DIFF_AHEAD_BEHIND_PILL,
                    )
                },
            );

            let branch_row = Stack::row(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0));
            widget(branch_row)
                .children((branch_select, ahead_behind_pill))
                .into_any()
        },
    );

    let toolbar = widget(
        Stack::row(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .width(LengthSpec::Fill)
            .padding_step(SpacingStep::Xxl, SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        branch_control,
        widget(Stack::spacer()),
        when(
            move || {
                let tab = tools.diff_subtab().get();
                tab.is_empty() || tab == "changes"
            },
            move || {
                segmented().label("代码变更视图").children((
                    bind_target(
                        segmented_option("未暂存")
                            .selected(move || !tools.diff_view_staged().get())
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::SetDiffViewStaged(false),
                                ));
                            }),
                        target_ids::DIFF_VIEW_UNSTAGED,
                    ),
                    bind_target(
                        segmented_option("已暂存")
                            .selected(move || tools.diff_view_staged().get())
                            .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::SetDiffViewStaged(true),
                                ));
                            }),
                        target_ids::DIFF_VIEW_STAGED,
                    ),
                ))
            },
        ),
        when(
            move || {
                let tab = tools.diff_subtab().get();
                !tab.is_empty() && tab != "changes"
            },
            move || {
                bind_target(
                    widget(
                        Button::new("← 代码变更")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SetDiffSubtab("changes"),
                        ));
                    }),
                    target_ids::DIFF_SUBTAB_CHANGES,
                )
            },
        ),
        when(
            move || tools.git_is_repo().get(),
            move || {
                bind_target(
                    widget(
                        ActionMenu::new()
                            .trigger_tool(
                                tabler::GIT_PULL_REQUEST,
                                "Git 工具",
                                ButtonKind::Subtle,
                            )
                            .accessible_name("Git 工具与视图菜单")
                            .placement(PopoverPlacement::Bottom),
                    )
                    .children((
                        bind_target(
                            widget(
                                ActionMenuItem::new("拉取索引 (Fetch)")
                                    .leading(tabler::REFRESH),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::GitFetch,
                                ));
                            }),
                            target_ids::DIFF_GIT_FETCH,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("拉取并合并 (Pull)")
                                    .leading(tabler::ARROW_DOWN),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::GitPull,
                                ));
                            }),
                            target_ids::DIFF_GIT_PULL,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("推送至远端 (Push)")
                                    .leading(tabler::ARROW_UP),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::GitPush,
                                ));
                            }),
                            target_ids::DIFF_GIT_PUSH,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("推送并关联上游 (push -u)")
                                    .leading(tabler::GIT_BRANCH),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::GitPushWithUpstream,
                                ));
                            }),
                            target_ids::DIFF_GIT_PUSH_UPSTREAM,
                        ),
                        when(
                            move || !tools.git_conflicts().is_empty(),
                            || {
                                widget(
                                    ActionMenuItem::new("继续变基 (Rebase Continue)")
                                        .leading(tabler::PLAYER_PLAY),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::GitRebaseContinue,
                                    ));
                                })
                            },
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("暂存当前更改 (Stash)")
                                    .leading(tabler::ARCHIVE),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::GitStashPush(None),
                                ));
                            }),
                            target_ids::DIFF_GIT_STASH_PUSH,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("恢复最新暂存 (Stash Pop)")
                                    .leading(tabler::ARCHIVE_OFF),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    ShellMsg::RequestConfirm(PendingConfirmAction::GitStashPop(
                                        None,
                                    )),
                                ));
                            }),
                            target_ids::DIFF_GIT_STASH_POP,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("新建本地分支...")
                                    .leading(tabler::GIT_BRANCH),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::ToggleNewBranchForm,
                                ));
                            }),
                            target_ids::DIFF_NEW_BRANCH_TOGGLE,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("分支列表")
                                    .leading(tabler::GIT_FORK),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::SetDiffSubtab("branches"),
                                ));
                            }),
                            target_ids::DIFF_SUBTAB_BRANCHES,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("提交历史")
                                    .leading(tabler::HISTORY),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::SetDiffSubtab("log"),
                                ));
                            }),
                            target_ids::DIFF_SUBTAB_LOG,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("暂存列表 (Stash)")
                                    .leading(tabler::LIST),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::SetDiffSubtab("stashes"),
                                ));
                            }),
                            target_ids::DIFF_SUBTAB_STASHES,
                        ),
                        bind_target(
                            widget(
                                ActionMenuItem::new("工作树 (Worktrees)")
                                    .leading(tabler::FOLDERS),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::SetDiffSubtab("worktrees"),
                                ));
                            }),
                            target_ids::DIFF_SUBTAB_WORKTREES,
                        ),
                    )),
                    target_ids::DIFF_REMOTE_MENU,
                )
            },
        ),
    ));

    let new_branch_bar = when(
        move || tools.git_is_repo().get() && tools.new_branch_form_open().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(SpacingStep::Xxl, SpacingStep::Sm)
                    .surface(SemanticColorRole::Subtle)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    Stack::row(0.0)
                        .width(LengthSpec::Px(0.0))
                        .grow(1.0)
                        .shrink(1.0)
                        .min_width(LengthSpec::Px(0.0))
                        .with_layout(|layout| {
                            layout.allow_shrink = true;
                        }),
                )
                .children(bind_target(
                    text_input()
                        .label("新分支名称")
                        .placeholder("输入新分支名称（如 feat/my-branch）")
                        .model(tools.draft_new_branch_name())
                        .on_cx(move |_, _: &TextSubmitted, cx| {
                            if !tools
                                .draft_new_branch_name()
                                .get_untracked()
                                .trim()
                                .is_empty()
                            {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::GitCreateBranch,
                                ));
                            }
                        }),
                    target_ids::DIFF_NEW_BRANCH_INPUT,
                )),
                bind_target(
                    widget(
                        Button::new("创建并切换")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small),
                    )
                    .flex_shrink(0.0)
                    .disabled(move || tools.draft_new_branch_name().get().trim().is_empty())
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::GitCreateBranch,
                        ));
                    }),
                    target_ids::DIFF_NEW_BRANCH_CREATE,
                ),
                bind_target(
                    widget(
                        IconButton::new(tabler::X, "取消新建分支")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small)
                            .with_tooltip("取消"),
                    )
                    .flex_shrink(0.0)
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::ToggleNewBranchForm,
                        ));
                    }),
                    target_ids::DIFF_NEW_BRANCH_CANCEL,
                ),
            ))
        },
    );

    let has_staged_files = move || {
        tools
            .git_entries()
            .get()
            .iter()
            .any(|e| e.bucket == "Staged")
    };

    let commit_bar = when(
        move || {
            let tab = tools.diff_subtab().get();
            tools.git_is_repo().get() && (tab.is_empty() || tab == "changes")
        },
        move || {
            dynamic(
                move || {
                    tools.diff_commit_expanded().get()
                        || tools.git_commit_amend().get()
                        || tools.draft_commit_message().get().contains('\n')
                },
                move |&expanded| {
                    if !expanded {
                        let compact_row = Stack::row(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .width(LengthSpec::Fill)
                            .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
                            .surface(SemanticColorRole::Subtle)
                            .min_width(LengthSpec::Px(0.0));
                        return widget(compact_row)
                            .children((
                                bind_target(
                                    text_input()
                                        .label("提交说明")
                                        .placeholder("输入提交说明...")
                                        .value(move || tools.draft_commit_message().get())
                                        .on_cx(move |_, ev: &nana_ui::runtime::TextChanged, _| {
                                            tools.draft_commit_message().set(ev.value.to_string());
                                        })
                                        .on_cx(move |_, _: &TextSubmitted, cx| {
                                            let can_commit = !tools
                                                .draft_commit_message()
                                                .get_untracked()
                                                .trim()
                                                .is_empty()
                                                && (has_staged_files()
                                                    || tools.git_commit_amend().get_untracked());
                                            if can_commit {
                                                cx.dispatch_program_all(DesktopMessage::from(
                                                    CodingMsg::GitCommitChanges,
                                                ));
                                            }
                                        }),
                                    target_ids::DIFF_COMMIT_INPUT,
                                )
                                .flex_grow(1.0)
                                .flex_shrink(1.0)
                                .min_width(LengthSpec::Px(0.0)),
                                bind_target(
                                    widget(
                                        IconButton::new(tabler::SPARKLES, "AI 生成提交信息")
                                            .kind(ButtonKind::Subtle)
                                            .size(ControlSize::Small)
                                            .with_tooltip("AI 生成提交信息"),
                                    )
                                    .disabled(move || tools.git_commit_generating().get())
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::GitGenerateCommitMessage,
                                        ));
                                    }),
                                    target_ids::DIFF_COMMIT_AI_GEN,
                                ),
                                bind_target(
                                    widget(
                                        IconButton::new(
                                            tabler::ARROWS_MAXIMIZE,
                                            "展开多行提交说明",
                                        )
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small)
                                        .with_tooltip("展开多行说明与 --amend"),
                                    )
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::ToggleDiffCommitExpanded,
                                        ));
                                    }),
                                    target_ids::DIFF_COMMIT_EXPAND,
                                ),
                                bind_target(
                                    widget(
                                        Button::new("提交")
                                            .kind(ButtonKind::Primary)
                                            .size(ControlSize::Small)
                                            .icon(tabler::GIT_COMMIT),
                                    )
                                    .disabled(move || {
                                        tools.draft_commit_message().get().trim().is_empty()
                                            || (!has_staged_files()
                                                && !tools.git_commit_amend().get())
                                    })
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::GitCommitChanges,
                                        ));
                                    }),
                                    target_ids::DIFF_COMMIT_SUBMIT,
                                ),
                            ))
                            .into_any();
                    }

                    let mut commit_editor =
                        TextArea::new(tools.draft_commit_message().get_untracked())
                            .accessible_name("提交说明输入框")
                            .placeholder("输入提交说明（支持多行，第一行为主题句）...");
                    {
                        let layout = commit_editor.style.layout_mut();
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.theme.min_height =
                            Some(ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(2.2));
                        layout.theme.max_height =
                            Some(ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(3.6));
                    }
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .padding_step(SpacingStep::Xxxl, SpacingStep::Sm)
                            .surface(SemanticColorRole::Subtle)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        bind_target(
                            widget(commit_editor).model(tools.draft_commit_message()),
                            target_ids::DIFF_COMMIT_INPUT,
                        ),
                        widget(
                            Stack::row(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            bind_target(
                                widget(Checkbox::new("修订上次提交 (--amend)", false))
                                    .checked(move || tools.git_commit_amend().get())
                                    .on_cx(|_, _: &ToggleChanged, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::ToggleGitCommitAmend,
                                        ));
                                    }),
                                target_ids::DIFF_COMMIT_AMEND,
                            ),
                            widget(Stack::spacer()),
                            bind_target(
                                widget(
                                    IconButton::new(tabler::ARROWS_MINIMIZE, "收起提交栏")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small)
                                        .with_tooltip("收起为单行提交栏"),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::ToggleDiffCommitExpanded,
                                    ));
                                }),
                                target_ids::DIFF_COMMIT_EXPAND,
                            ),
                            bind_target(
                                widget(
                                    Button::new("AI 生成")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small)
                                        .icon(tabler::SPARKLES),
                                )
                                .label(move || {
                                    if tools.git_commit_generating().get() {
                                        String::from("生成中...")
                                    } else {
                                        String::from("AI 生成")
                                    }
                                })
                                .disabled(move || tools.git_commit_generating().get())
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::GitGenerateCommitMessage,
                                    ));
                                }),
                                target_ids::DIFF_COMMIT_AI_GEN,
                            ),
                            bind_target(
                                widget(
                                    Button::new("提交")
                                        .kind(ButtonKind::Primary)
                                        .size(ControlSize::Small)
                                        .icon(tabler::GIT_COMMIT),
                                )
                                .disabled(move || {
                                    tools.draft_commit_message().get().trim().is_empty()
                                        || (!has_staged_files() && !tools.git_commit_amend().get())
                                })
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(
                                        crate::messages::DesktopMessage::from(
                                            CodingMsg::GitCommitChanges,
                                        ),
                                    );
                                }),
                                target_ids::DIFF_COMMIT_SUBMIT,
                            ),
                        )),
                    ))
                    .into_any()
                },
            )
        },
    );

    let inline_confirm_banner = when(
        move || !tools.pending_git_confirm_kind().get().is_empty(),
        move || {
            let kind = tools.pending_git_confirm_kind().get();
            let target = tools.pending_git_confirm_target().get();
            let prompt_text = match kind.as_str() {
                "delete_branch" => format!("确认删除本地分支「{target}」？"),
                "force_delete_branch" => format!("确认强制删除未合并分支「{target}」？此操作不可撤销。"),
                "drop_stash" => format!("确认丢弃 stash@{{{target}}}？"),
                "remove_worktree" => {
                    let force = tools.git_worktree_force_remove().get();
                    if force {
                        format!("确认强制移除工作树 {target}？")
                    } else {
                        format!("确认移除工作树 {target}？")
                    }
                }
                "merge_abort" => String::from("确认中止当前合并并恢复合并前状态？"),
                _ => format!("确认执行操作：{kind}？"),
            };
            let mut card = Card::new()
                .kind(CardKind::Outlined)
                .border(SemanticColorRole::Warning)
                .radius(RadiusTier::Md);
            card.style = card.style.clone().padding_step(SpacingStep::Md, SpacingStep::Sm);
            card.style.layout_mut().width = Some(LengthSpec::Fill);
            widget(card).children(
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingStep::Xs)
                        .wrap(true)
                        .align(AlignSpec::Center),
                )
                .children((
                    widget(
                        Text::new(prompt_text)
                            .role(TypeRole::Hint)
                            .weight(TextWeight::Medium)
                            .color(SemanticColorRole::Warning),
                    )
                    .flex_grow(1.0)
                    .flex_shrink(1.0),
                    widget(
                        Button::new("确认")
                            .kind(ButtonKind::Primary)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ConfirmGitInlineAction,
                        ));
                    }),
                    widget(
                        Button::new("取消")
                            .kind(ButtonKind::Text)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::CancelGitInlineConfirm,
                        ));
                    }),
                )),
            )
        },
    );

    let body_area = dynamic(
        move || tools.diff_subtab().get(),
        move |subtab| match subtab.as_str() {
            "branches" => build_git_branches_view(store).into_any(),
            "log" => build_git_log_view(store).into_any(),
            "stashes" => build_git_stashes_view(store).into_any(),
            "worktrees" => build_git_worktrees_view(store).into_any(),
            _ => build_diff_changes_split(store).into_any(),
        },
    )
    .grow();

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        toolbar,
        divider(),
        new_branch_bar,
        inline_confirm_banner,
        body_area,
        divider(),
        commit_bar,
    ))
}

fn build_diff_changes_split(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    dynamic(
        move || shell.inspector_width_px().get() >= WIDE_DIFF_THRESHOLD_PX,
        move |is_wide| {
            let list_el = build_diff_files_list(store);
            let detail_el = build_diff_detail_pane(store);
            if *is_wide {
                let split_model = SplitPaneModel::new(
                    SplitAxis::Horizontal,
                    WIDE_DIFF_LIST_WIDTH_PX,
                    180.0,
                    420.0,
                );
                widget(SplitPane::new(&split_model))
                    .first(list_el)
                    .second(detail_el)
                    .into_any()
            } else {
                let split_model = SplitPaneModel::new(
                    SplitAxis::Vertical,
                    COMPACT_DIFF_LIST_HEIGHT_PX,
                    120.0,
                    420.0,
                );
                widget(SplitPane::new(&split_model))
                    .first(list_el)
                    .second(detail_el)
                    .into_any()
            }
        },
    )
    .grow()
}

fn build_git_log_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let header = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .padding_step(SpacingStep::Xl, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("近期提交记录")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text),
        ),
        widget(Stack::spacer()),
        widget(
            Button::new("刷新")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::REFRESH),
        )
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                CodingMsg::GitRefreshLog,
            ));
        }),
    ));

    let list_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .padding_step(SpacingStep::Xl, SpacingStep::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || !tools.git_is_repo().get(),
            || {
                empty_state("当前工作区未初始化 Git 仓库")
                    .compact(true)
                    .into_any()
            },
        ),
        when(
            move || tools.git_is_repo().get() && tools.git_log_entries().is_empty(),
            || {
                empty_state("暂无提交记录")
                    .message(Some(Arc::from("点击右上角刷新以加载近期提交历史。")))
                    .compact(true)
                    .into_any()
            },
        ),
        when(
            move || !tools.git_commit_preview_hash().get().is_empty(),
            move || {
                let mut card = Card::new()
                    .kind(CardKind::Outlined)
                    .border(SemanticColorRole::Border)
                    .radius(RadiusTier::Md);
                card.style = card
                    .style
                    .clone()
                    .padding_step(SpacingStep::Md, SpacingStep::Sm);
                card.style.layout_mut().width = Some(LengthSpec::Fill);
                widget(card).children(
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Stack::bar(0.0)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            widget(
                                Text::new("")
                                    .role(TypeRole::Hint)
                                    .weight(TextWeight::Semibold)
                                    .color(SemanticColorRole::Accent)
                                    .truncating(),
                            )
                            .value(move || {
                                let hash = tools.git_commit_preview_hash().get();
                                let short: String = hash.chars().take(8).collect();
                                if tools.git_commit_preview_truncated().get() {
                                    format!("提交详情 · {short}（已截断）")
                                } else {
                                    format!("提交详情 · {short}")
                                }
                            }),
                            widget(Stack::spacer()),
                            widget(
                                IconButton::tool(tabler::X, "关闭提交详情").kind(ButtonKind::Text),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::ClearGitCommitPreview,
                                ));
                            }),
                        )),
                        widget(vertical_fill_scroll("提交详情内容")).children(
                            widget(
                                Text::new("")
                                    .role(TypeRole::Meta)
                                    .color(SemanticColorRole::Text),
                            )
                            .value(move || tools.git_commit_preview_text().get()),
                        ),
                    )),
                )
            },
        ),
        tools
            .git_log_entries()
            .keyed(|entry| entry.hash.clone())
            .each(|entry| {
                let commit_hash = entry.hash().get_untracked();
                widget(outlined_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || Arc::<str>::from(entry.short_hash().get()))
                            .tone(StatusTone::Info)
                            .compact(true),
                        widget(
                            Text::new("")
                                .weight(TextWeight::Medium)
                                .color(SemanticColorRole::Text)
                                .truncating(),
                        )
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0))
                        .value(move || entry.subject().get()),
                        widget(Stack::spacer()),
                        widget(
                            Button::new("详情")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(
                                CodingMsg::InspectGitCommit(commit_hash.clone()),
                            ));
                        }),
                    )),
                    widget(
                        Text::new("")
                            .role(TypeRole::Hint)
                            .color(SemanticColorRole::Muted),
                    )
                    .value(move || {
                        format!(
                            "{} · {}",
                            entry.author_name().get(),
                            entry.timestamp().get()
                        )
                    }),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        header,
        divider(),
        widget(vertical_fill_scroll("提交记录列表")).children(list_body),
    ))
}

fn build_git_stashes_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let header = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .padding_step(SpacingStep::Xl, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("暂存列表 (Stash)")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text),
        ),
        widget(Stack::spacer()),
        widget(
            Button::new("暂存当前更改")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::ARCHIVE),
        )
        .disabled(move || !tools.git_is_repo().get())
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                CodingMsg::GitStashPush(None),
            ));
        }),
        widget(
            Button::new("刷新")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::REFRESH),
        )
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                CodingMsg::GitRefreshStashes,
            ));
        }),
    ));

    let list_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .padding_step(SpacingStep::Xl, SpacingStep::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || tools.git_stashes().is_empty(),
            || {
                empty_state("暂无暂存条目")
                    .message(Some(Arc::from(
                        "可通过“暂存当前更改”保存未提交的工作区改动。",
                    )))
                    .compact(true)
                    .into_any()
            },
        ),
        tools
            .git_stashes()
            .keyed(|entry| format!("{}:{}", entry.index, entry.reference))
            .each(|entry| {
                let stash_idx = entry.index().get_untracked();
                let preview_idx = stash_idx;
                let apply_idx = stash_idx;
                let drop_idx = stash_idx;
                let preview_tid = format!("{}{stash_idx}", target_ids::DIFF_STASH_PREVIEW_PREFIX);
                let apply_tid = format!("{}{stash_idx}", target_ids::DIFF_STASH_APPLY_PREFIX);
                let drop_tid = format!("{}{stash_idx}", target_ids::DIFF_STASH_DROP_PREFIX);
                widget(outlined_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || Arc::<str>::from(entry.reference().get()))
                            .tone(StatusTone::Info)
                            .compact(true),
                        when(
                            move || !entry.branch().get().is_empty(),
                            move || {
                                status_badge(move || Arc::<str>::from(entry.branch().get()))
                                    .tone(StatusTone::Neutral)
                                    .compact(true)
                            },
                        ),
                        widget(Stack::spacer()),
                        bind_target_dynamic(
                            widget(
                                Button::new("预览")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::GitStashShow(Some(preview_idx)),
                                ));
                            }),
                            preview_tid,
                        ),
                        bind_target_dynamic(
                            widget(
                                Button::new("应用")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::GitStashApply(Some(apply_idx)),
                                ));
                            }),
                            apply_tid,
                        ),
                        widget(
                            Button::new("弹出恢复")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::RequestConfirm(PendingConfirmAction::GitStashPop(Some(
                                    stash_idx,
                                ))),
                            ));
                        }),
                        bind_target_dynamic(
                            widget(
                                Button::new("丢弃")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::RequestGitInlineConfirm {
                                        kind: String::from("drop_stash"),
                                        target: drop_idx.to_string(),
                                    },
                                ));
                            }),
                            drop_tid,
                        ),
                    )),
                    widget(Text::new("").color(SemanticColorRole::Text))
                        .value(move || entry.message().get()),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )),
        when(
            move || !tools.git_stash_preview_ref().get().is_empty(),
            move || {
                let preview_ref = tools.git_stash_preview_ref().get();
                let preview_files = tools.git_stash_preview_files().get();
                let preview_truncated = tools.git_stash_preview_truncated().get();
                let is_split = store.shell().diff_split_layout().get();
                let layout = if is_split {
                    DiffLayout::Split
                } else {
                    DiffLayout::Unified
                };
                widget(outlined_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center),
                    )
                    .children((
                        widget(
                            Text::new(format!("暂存差异预览 · {preview_ref}"))
                                .role(TypeRole::Hint)
                                .weight(TextWeight::Semibold)
                                .color(SemanticColorRole::Text),
                        ),
                        preview_truncated.then(|| {
                            status_badge("已截断")
                                .tone(StatusTone::Warning)
                                .compact(true)
                        }),
                    )),
                    if preview_files.is_empty() {
                        empty_state("该暂存条目无文本差异")
                            .compact(true)
                            .into_any()
                    } else {
                        widget(
                            Stack::column(0.0)
                                .gap_step(SpacingStep::Sm)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children(
                            preview_files
                                .into_iter()
                                .map(|file| {
                                    let hunks = map_diff_hunks(&file.hunks);
                                    widget(Stack::column(0.0).gap_step(SpacingStep::Xxs)).children((
                                        widget(PathText::new(display_path(&file.path, false))),
                                        widget(
                                            DiffView::new(hunks)
                                                .review_actions(DiffReviewActions::None)
                                                .layout(layout),
                                        ),
                                    ))
                                })
                                .collect::<Vec<_>>(),
                        )
                        .into_any()
                    },
                ))
            },
        ),
    ));

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        header,
        divider(),
        widget(vertical_fill_scroll("暂存条目列表")).children(list_body),
    ))
}

fn build_git_worktrees_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let add_form = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xs)
            .padding_step(SpacingStep::Xl, SpacingStep::Sm)
            .surface(SemanticColorRole::Subtle)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Text::new("Git 工作树")
                    .role(TypeRole::Hint)
                    .weight(TextWeight::Semibold)
                    .color(SemanticColorRole::Text),
            ),
            widget(Stack::spacer()),
            widget(
                Button::new("刷新")
                    .kind(ButtonKind::Subtle)
                    .size(ControlSize::Small)
                    .icon(tabler::REFRESH),
            )
            .on_cx(|_, _: &Activate, cx| {
                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                    CodingMsg::GitRefreshWorktrees,
                ));
            }),
        )),
        widget(
            Stack::row(0.0)
                .gap_step(SpacingStep::Sm)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            widget(
                Stack::row(0.0)
                    .width(LengthSpec::Px(0.0))
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.allow_shrink = true;
                    }),
            )
            .children(bind_target(
                text_input()
                    .label("工作树路径")
                    .placeholder("相对或子目录路径（如 .worktrees/feat）")
                    .model(tools.draft_worktree_path()),
                target_ids::DIFF_WORKTREE_PATH_INPUT,
            )),
            widget(
                Stack::row(0.0)
                    .width(LengthSpec::Px(0.0))
                    .grow(1.0)
                    .shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .with_layout(|layout| {
                        layout.allow_shrink = true;
                    }),
            )
            .children(bind_target(
                text_input()
                    .label("分支名（可选）")
                    .placeholder("新分支或已有分支（留空则分离）")
                    .model(tools.draft_worktree_branch()),
                target_ids::DIFF_WORKTREE_BRANCH_INPUT,
            )),
            bind_target(
                widget(
                    Button::new("新增")
                        .kind(ButtonKind::Primary)
                        .size(ControlSize::Small),
                )
                .flex_shrink(0.0)
                .disabled(move || {
                    !tools.git_is_repo().get()
                        || tools.draft_worktree_path().get().trim().is_empty()
                })
                .on_cx(move |_, _: &Activate, cx| {
                    let path = tools.draft_worktree_path().get_untracked();
                    let branch = tools.draft_worktree_branch().get_untracked();
                    let branch_opt = (!branch.trim().is_empty()).then_some(branch);
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::GitWorktreeAdd {
                            path,
                            branch: branch_opt,
                        },
                    ));
                }),
                target_ids::DIFF_WORKTREE_ADD,
            ),
        )),
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Sm)
                .wrap(true)
                .align(AlignSpec::Center)
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            dynamic(
                move || tools.git_branches().get(),
                move |branches| {
                    if branches.is_empty() {
                        return ().into_any();
                    }
                    let opts: Vec<SelectOption> = branches
                        .iter()
                        .map(|b| SelectOption::new(b.clone(), b.clone()))
                        .collect();
                    let cur = tools.draft_worktree_branch().get();
                    let selected = (!cur.is_empty()).then(|| Arc::from(cur.as_str()));
                    widget(
                        Select::new(selected)
                            .label("选择已有分支")
                            .placeholder("选择已有分支填充")
                            .size(ControlSize::Small)
                            .fit_options(true)
                            .options(opts),
                    )
                    .on_cx(move |_, ev: &SelectChanged, _| {
                        tools.draft_worktree_branch().set(ev.value.to_string());
                    })
                    .into_any()
                },
            ),
            bind_target(
                widget(Checkbox::new("移除时强制清理 (--force)", false))
                    .checked(move || tools.git_worktree_force_remove().get())
                    .on_cx(|_, _: &ToggleChanged, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(
                            CodingMsg::ToggleGitWorktreeForceRemove,
                        ));
                    }),
                target_ids::DIFF_WORKTREE_FORCE_TOGGLE,
            ),
        )),
    ));

    let list_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Sm)
            .padding_step(SpacingStep::Xl, SpacingStep::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || tools.git_worktrees().is_empty(),
            || {
                empty_state("暂无工作树记录")
                    .message(Some(Arc::from("点击刷新或填写上方路径创建隔离工作树。")))
                    .compact(true)
                    .into_any()
            },
        ),
        tools
            .git_worktrees()
            .keyed(|wt| wt.path.clone())
            .each(|wt| {
                let wt_path = wt.path().get_untracked();
                let open_path = wt_path.clone();
                let remove_path = wt_path.clone();
                let open_target_id =
                    format!("{}{}", target_ids::DIFF_WORKTREE_OPEN_PREFIX, wt_path);
                let remove_target_id =
                    format!("{}{}", target_ids::DIFF_WORKTREE_REMOVE_PREFIX, wt_path);
                let is_bare = wt.is_bare().get_untracked();
                widget(outlined_item_card(SpacingStep::Sm)).children((
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || {
                            let branch = wt.branch().get();
                            if !branch.is_empty() {
                                Arc::<str>::from(branch)
                            } else if wt.is_detached().get() {
                                Arc::<str>::from("游离 HEAD")
                            } else if wt.is_bare().get() {
                                Arc::<str>::from("裸仓库")
                            } else {
                                Arc::<str>::from("工作树")
                            }
                        })
                        .tone(StatusTone::Info)
                        .compact(true),
                        when(
                            move || !wt.head().get().is_empty(),
                            move || {
                                status_badge(move || {
                                    let head: String = wt.head().get().chars().take(8).collect();
                                    Arc::<str>::from(head)
                                })
                                .tone(StatusTone::Neutral)
                                .compact(true)
                            },
                        ),
                        widget(Stack::spacer()),
                        (!is_bare).then(|| {
                            bind_target_dynamic(
                                widget(
                                    Button::new("切入工作区")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        ShellMsg::OpenProjectFolder(open_path.clone()),
                                    ));
                                }),
                                open_target_id,
                            )
                        }),
                        (!is_bare).then(|| {
                            bind_target_dynamic(
                                widget(
                                    Button::new("移除")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::RequestGitInlineConfirm {
                                            kind: String::from("remove_worktree"),
                                            target: remove_path.clone(),
                                        },
                                    ));
                                }),
                                remove_target_id,
                            )
                        }),
                    )),
                    widget(PathText::new(display_path(&wt_path, false)))
                        .flex_shrink(1.0)
                        .min_width(LengthSpec::Px(0.0)),
                ))
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        add_form,
        divider(),
        widget(vertical_fill_scroll("Git 工作树列表")).children(list_body),
    ))
}

fn build_diff_files_list(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let header = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .padding_step(SpacingStep::Lg, SpacingStep::Xs)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::bar(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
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
                move || !shell.activity_focus_id().get().is_empty(),
                || {
                    bind_target(
                        widget(
                            Button::new("全部")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(|_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::OpenActivityDetail {
                                    tab: WorkbenchTab::Diff,
                                    focus_id: None,
                                },
                            ));
                        }),
                        target_ids::DIFF_FOCUS_CLEAR,
                    )
                },
            ),
        )),
        when(
            move || !tools.git_entries().is_empty(),
            move || {
                widget(
                    Stack::bar(0.0)
                        .gap_step(SpacingRole::Buttons)
                        .wrap(true)
                        .align(AlignSpec::Center)
                        .min_width(LengthSpec::Px(0.0)),
                )
                .children((
                    when(
                        move || {
                            tools
                                .git_entries()
                                .get()
                                .iter()
                                .any(|e| e.bucket != "Staged")
                        },
                        || {
                            bind_target(
                                widget(
                                    Button::new("全部暂存")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        CodingMsg::GitStageAll,
                                    ));
                                }),
                                target_ids::DIFF_STAGE_ALL,
                            )
                        },
                    ),
                    when(
                        move || {
                            tools
                                .git_entries()
                                .get()
                                .iter()
                                .any(|e| e.bucket == "Staged")
                        },
                        || {
                            bind_target(
                                widget(
                                    Button::new("全部取消暂存")
                                        .kind(ButtonKind::Subtle)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        CodingMsg::GitUnstageAll,
                                    ));
                                }),
                                target_ids::DIFF_UNSTAGE_ALL,
                            )
                        },
                    ),
                ))
            },
        ),
    ));

    let conflicts_section = when(
        move || !tools.git_conflicts().is_empty(),
        move || {
            let mut card = Card::new()
                .kind(CardKind::Outlined)
                .border(SemanticColorRole::Danger)
                .radius(RadiusTier::Md);
            card.style = card.style.clone().padding_step(SpacingStep::Md, SpacingStep::Sm);
            card.style.layout_mut().width = Some(LengthSpec::Fill);
            widget(card).children(
                widget(Stack::column(0.0).gap_step(SpacingStep::Xs).width(LengthSpec::Fill))
                    .children((
                        widget(Stack::bar(0.0).gap_step(SpacingStep::Xs).align(AlignSpec::Center))
                            .children((
                                widget(
                                    Text::new("冲突文件 (Conflicts)")
                                        .role(TypeRole::Hint)
                                        .weight(TextWeight::Semibold)
                                        .color(SemanticColorRole::Danger),
                                ),
                        status_badge(move || {
                            Arc::<str>::from(format!("{} 处", tools.git_conflicts().len()))
                        })
                        .tone(StatusTone::Danger)
                        .compact(true),
                        widget(Stack::spacer()),
                        bind_target(
                            widget(
                                Button::new("中止合并")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::RequestGitInlineConfirm {
                                        kind: String::from("merge_abort"),
                                        target: String::new(),
                                    },
                                ));
                            }),
                            target_ids::DIFF_MERGE_ABORT,
                        ),
                    )),
                    tools
                        .git_conflicts()
                        .keyed(|c| format!("{}:{}", c.status, c.path))
                        .each(move |c| {
                            let c_path = c.path().get_untracked();
                            let open_path = c_path.clone();
                            let ours_path = c_path.clone();
                            let theirs_path = c_path.clone();
                            let ours_tid =
                                format!("{}{}", target_ids::DIFF_CONFLICT_OURS_PREFIX, c_path);
                            let theirs_tid =
                                format!("{}{}", target_ids::DIFF_CONFLICT_THEIRS_PREFIX, c_path);
                            widget(
                                Stack::bar(0.0)
                                    .gap_step(SpacingStep::Xs)
                                    .wrap(true)
                                    .align(AlignSpec::Center)
                                    .min_width(LengthSpec::Px(0.0)),
                            )
                                .children((
                                    status_badge(move || Arc::<str>::from(c.status().get()))
                                        .tone(StatusTone::Danger)
                                        .compact(true),
                                    widget(
                                        ListItem::new(display_path(&c_path, false))
                                            .role(ListItemRole::Button)
                                            .size(ControlSize::Small),
                                    )
                                    .flex_grow(1.0)
                                    .flex_shrink(1.0)
                                    .min_width(LengthSpec::Px(0.0))
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            ShellMsg::OpenActivityDetail {
                                                tab: WorkbenchTab::Files,
                                                focus_id: None,
                                            },
                                        ));
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::SelectWorkspaceFile(open_path.clone()),
                                        ));
                                    }),
                                    bind_target_dynamic(
                                        widget(
                                            Button::new("采用当前 (Ours)")
                                                .kind(ButtonKind::Subtle)
                                                .size(ControlSize::Small),
                                        )
                                        .on_cx(move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::GitResolveConflict {
                                                    path: ours_path.clone(),
                                                    ours: true,
                                                },
                                            ));
                                        }),
                                        ours_tid,
                                    ),
                                    bind_target_dynamic(
                                        widget(
                                            Button::new("采用传入 (Theirs)")
                                                .kind(ButtonKind::Subtle)
                                                .size(ControlSize::Small),
                                        )
                                        .on_cx(move |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::GitResolveConflict {
                                                    path: theirs_path.clone(),
                                                    ours: false,
                                                },
                                            ));
                                        }),
                                        theirs_tid,
                                    ),
                                ))
                        })
                        .container(widget(Stack::column(0.0).gap_step(SpacingStep::Xxs))),
                )),
            )
        },
    );

    let list_body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Xxs)
            .padding_step(SpacingStep::Md, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        conflicts_section,
        when(
            move || tools.git_entries().is_empty() && tools.git_conflicts().is_empty(),
            move || {
                empty_state(move || {
                    if tools.git_is_repo().get() {
                        Arc::<str>::from("工作区无改动")
                    } else {
                        Arc::<str>::from("暂无状态记录")
                    }
                })
                .message(move || Some(Arc::<str>::from(tools.git_status_summary().get())))
                .compact(true)
            },
        ),
        tools
            .git_entries()
            .keyed(|entry| entry.id.clone())
            .each(move |entry| {
                let entry_id = entry.id().get_untracked();
                let path = entry.path().get_untracked();
                let bucket = entry.bucket().get_untracked();
                let focus_path = path.clone();
                let active_path = path.clone();
                let stage_path = path.clone();
                let unstage_path = path.clone();
                let discard_path = path.clone();
                let is_staged = bucket == "Staged";
                let is_untracked = bucket == "Untracked";

                let status_mark = widget(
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
                .flex_shrink(0.0);

                let action_menu = if is_staged {
                    bind_target(
                        widget(
                            ActionMenu::new()
                                .trigger_icon(tabler::DOTS, "文件操作")
                                .bare_trigger(true)
                                .compact_trigger(true)
                                .placement(PopoverPlacement::Left),
                        )
                        .children(bind_target(
                            widget(ActionMenuItem::new("取消暂存").leading(tabler::ARROW_BACK_UP))
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        CodingMsg::GitUnstageFile(unstage_path.clone()),
                                    ));
                                }),
                            target_ids::diff_file_unstage_target_id(&entry_id),
                        )),
                        target_ids::diff_file_menu_target_id(&entry_id),
                    )
                    .into_any()
                } else {
                    bind_target(
                        widget(
                            ActionMenu::new()
                                .trigger_icon(tabler::DOTS, "文件操作")
                                .bare_trigger(true)
                                .compact_trigger(true)
                                .placement(PopoverPlacement::Left),
                        )
                        .children((
                            bind_target(
                                widget(ActionMenuItem::new("暂存").leading(tabler::PLUS)).on_cx(
                                    move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                CodingMsg::GitStageFile(stage_path.clone()),
                                            ),
                                        );
                                    },
                                ),
                                target_ids::diff_file_stage_target_id(&entry_id),
                            ),
                            bind_target(
                                widget(ActionMenuItem::new("放弃更改").leading(tabler::TRASH))
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                ShellMsg::RequestConfirm(
                                                    PendingConfirmAction::GitDiscardFile(
                                                        discard_path.clone(),
                                                    ),
                                                ),
                                            ),
                                        );
                                    }),
                                target_ids::diff_file_discard_target_id(&entry_id),
                            ),
                        )),
                        target_ids::diff_file_menu_target_id(&entry_id),
                    )
                    .into_any()
                };

                let display = display_path(&path, false);
                let mut path_style = NodeStyle::default();
                path_style.layout_mut().pointer_events = Some(PointerEventsSpec::None);
                let path_view = widget(PathText::new(display.clone()).style(path_style))
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0));

                bind_target(
                    widget(
                        ListItem::new(display.clone())
                            .size(ControlSize::Small)
                            .with_tooltip(display),
                    )
                    .leading(status_mark)
                    .content(path_view)
                    .trailing(action_menu)
                    .bind(move |item| {
                        item.selected = shell.activity_focus_id().get() == active_path
                            && (is_staged == tools.diff_view_staged().get());
                    })
                    .on_cx(move |_, _: &Activate, cx| {
                        if tools.diff_view_staged().get_untracked() != is_staged {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::SetDiffViewStaged(is_staged),
                            ));
                        }
                        if is_untracked {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::LoadUntrackedDiffPreview(focus_path.clone()),
                            ));
                        }
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::OpenActivityDetail {
                                tab: WorkbenchTab::Diff,
                                focus_id: Some(focus_path.clone()),
                            },
                        ));
                    }),
                    target_ids::diff_file_target_id(&entry_id),
                )
            })
            .container(widget(
                Stack::column(0.0)
                    .gap_step(SpacingStep::Xxs)
                    .min_width(LengthSpec::Px(0.0)),
            )),
    ));

    let list_scroll = widget(vertical_fill_scroll("变更文件列表")).children(list_body);

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((header, divider(), list_scroll))
}

fn build_diff_detail_pane(store: Store<WorkbenchStore>) -> impl IntoView {
    let shell = store.shell();
    let tools = store.tools();
    let files_detail_list = dynamic(
        move || {
            let view_staged = tools.diff_view_staged().get();
            let focus = shell.activity_focus_id().get();
            let untracked_focus = if !view_staged && !focus.is_empty() {
                tools
                    .git_entries()
                    .get()
                    .iter()
                    .any(|e| e.bucket == "Untracked" && e.path == focus)
                    .then(|| focus.clone())
            } else {
                None
            };
            let files = if view_staged {
                tools.staged_diff_files().get()
            } else {
                tools.diff_files().get()
            };
            (
                focus,
                untracked_focus,
                files,
                shell.diff_split_layout().get(),
                view_staged,
            )
        },
        move |(focus, untracked_focus, diff_files, is_split, view_staged)| {
            if let Some(untracked_path) = untracked_focus {
                return build_untracked_file_detail(store, untracked_path, *is_split).into_any();
            }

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

            build_diff_file_detail(store, file, *is_split, *view_staged).into_any()
        },
    )
    .grow();

    widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Md)
            .padding_step(SpacingStep::Xl, SpacingStep::Lg)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        when(
            move || {
                if tools.diff_view_staged().get() {
                    tools.staged_diff_truncated().get()
                } else {
                    tools.git_diff_truncated().get()
                }
            },
            || {
                callout(
                    tabler::ALERT_TRIANGLE,
                    StatusTone::Warning,
                    "变更内容较长，已截断显示",
                )
                .trailing(
                    widget(
                        Button::new("加载完整差异")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(CodingMsg::ExpandFullDiff));
                    }),
                )
            },
        ),
        files_detail_list,
    ))
}

fn build_diff_detail_header(
    file_path: &str,
    view_staged: bool,
    badge_text: Arc<str>,
) -> impl IntoView {
    let open_path = file_path.to_owned();
    let file_action_path = file_path.to_owned();
    let file_discard_path = file_path.to_owned();
    let display = display_path(file_path, false);
    let mut path_style = NodeStyle::default();
    path_style.layout_mut().pointer_events = Some(PointerEventsSpec::None);

    let mut path_item = ListItem::new(display.clone())
        .role(ListItemRole::Button)
        .size(ControlSize::Small)
        .with_tooltip(display.clone());
    {
        let layout = path_item.style.layout_mut();
        layout.width = Some(LengthSpec::Shrink);
        layout.min_width = Some(LengthSpec::Px(0.0));
        layout.flex_shrink = Some(1.0);
        layout.allow_shrink = true;
    }

    widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Xs)
            .align(AlignSpec::Center)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Stack::row(0.0)
                .gap_step(SpacingStep::Xs)
                .align(AlignSpec::Center)
                .width(LengthSpec::Px(0.0))
                .grow(1.0)
                .shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .with_layout(|layout| {
                    layout.allow_shrink = true;
                }),
        )
        .children((
            bind_target(
                widget(path_item)
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .content(
                        widget(PathText::new(display).style(path_style))
                            .flex_shrink(1.0)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::OpenActivityDetail {
                                tab: WorkbenchTab::Files,
                                focus_id: None,
                            },
                        ));
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::SelectWorkspaceFile(open_path.clone()),
                        ));
                    }),
                target_ids::DIFF_DETAIL_OPEN_FILE,
            ),
            status_badge(badge_text)
                .tone(StatusTone::Neutral)
                .compact(true),
        )),
        if view_staged {
            bind_target(
                widget(
                    Button::new("取消暂存文件")
                        .kind(ButtonKind::Subtle)
                        .size(ControlSize::Small),
                )
                .flex_shrink(0.0)
                .on_cx(move |_, _: &Activate, cx| {
                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                        CodingMsg::GitUnstageFile(file_action_path.clone()),
                    ));
                }),
                target_ids::DIFF_DETAIL_UNSTAGE_FILE,
            )
            .into_any()
        } else {
            widget(Stack::row(0.0).gap_step(SpacingRole::Buttons).shrink(0.0))
                .children((
                    bind_target(
                        widget(
                            Button::new("暂存文件")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                CodingMsg::GitStageFile(file_action_path.clone()),
                            ));
                        }),
                        target_ids::DIFF_DETAIL_STAGE_FILE,
                    ),
                    bind_target(
                        widget(
                            Button::new("放弃文件")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                ShellMsg::RequestConfirm(PendingConfirmAction::GitDiscardFile(
                                    file_discard_path.clone(),
                                )),
                            ));
                        }),
                        target_ids::DIFF_DETAIL_DISCARD_FILE,
                    ),
                ))
                .into_any()
        },
    ))
}

fn build_untracked_file_detail(
    store: Store<WorkbenchStore>,
    file_path: &str,
    is_split: bool,
) -> impl IntoView {
    let tools = store.tools();
    let target_path = file_path.to_owned();
    let fallback_load_path = file_path.to_owned();
    let header = build_diff_detail_header(file_path, false, Arc::from("未跟踪文件"));

    let body = dynamic(
        move || {
            let loaded = tools.untracked_preview_path().get() == target_path;
            (
                loaded,
                tools.untracked_preview_binary().get(),
                tools.untracked_preview_truncated().get(),
                if loaded {
                    tools.untracked_preview_lines().get()
                } else {
                    Vec::new()
                },
            )
        },
        move |(loaded, is_binary, truncated, lines)| {
            if !*loaded {
                let load_path = fallback_load_path.clone();
                return empty_state("未跟踪的新增文件")
                    .message(Some(Arc::from(
                        "该文件尚未纳入 Git 跟踪。可加载文本预览、点击“暂存文件”纳入暂存区，或点击上方路径在编辑器中打开。",
                    )))
                    .compact(true)
                    .action(
                        widget(
                            Button::new("加载文件内容预览")
                                .kind(ButtonKind::Subtle)
                                .size(ControlSize::Small),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            if !load_path.is_empty() {
                                cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                    CodingMsg::LoadUntrackedDiffPreview(load_path.clone()),
                                ));
                            }
                        }),
                    )
                    .into_any();
            }
            if *is_binary {
                return empty_state("二进制文件不支持文本预览")
                    .message(Some(Arc::from("可点击“暂存文件”直接将其纳入暂存区。")))
                    .compact(true)
                    .into_any();
            }
            if lines.is_empty() {
                return empty_state("空文件")
                    .message(Some(Arc::from("该未跟踪文件当前内容为空。")))
                    .compact(true)
                    .into_any();
            }
            let diff_lines: Vec<DiffLine> = lines
                .iter()
                .enumerate()
                .map(|(idx, line)| DiffLine::added((idx + 1) as u32, line.as_str()))
                .collect();
            let hunk_header = format!("@@ -0,0 +1,{} @@ 新增文件预览", diff_lines.len());
            let hunks: Arc<[DiffHunk]> = Arc::from(vec![DiffHunk::new(hunk_header, diff_lines)]);
            let layout = if is_split {
                DiffLayout::Split
            } else {
                DiffLayout::Unified
            };
            let mut diff_view = DiffView::new(hunks)
                .review_actions(DiffReviewActions::None)
                .layout(layout);
            {
                let style_layout = diff_view.style.layout_mut();
                style_layout.flex_grow = Some(1.0);
                style_layout.flex_shrink = Some(1.0);
            }
            let diff_widget = widget(diff_view).on_cx(move |_, event: &DiffEvent, cx| {
                if let DiffEvent::LayoutChanged { layout } = event {
                    let want_split = *layout == DiffLayout::Split;
                    if store.shell().diff_split_layout().get_untracked() != want_split {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::ToggleDiffLayout,
                        ));
                    }
                }
            });
            widget(
                Stack::fill_column(0.0)
                    .gap_step(SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0))
                    .min_height(LengthSpec::Px(0.0)),
            )
            .children((
                (*truncated).then(|| {
                    callout(
                        tabler::ALERT_TRIANGLE,
                        StatusTone::Warning,
                        "未跟踪文件内容较长，已截断预览前 200 行",
                    )
                    .quiet()
                }),
                diff_widget,
            ))
            .into_any()
        },
    )
    .grow();

    widget(
        Stack::fill_column(0.0)
            .gap_step(SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((header, body))
}

fn build_diff_file_detail(
    store: Store<WorkbenchStore>,
    file: &DiffFileRow,
    is_split: bool,
    view_staged: bool,
) -> impl IntoView {
    let badge_text: Arc<str> = if file.is_binary {
        Arc::from("二进制文件")
    } else {
        Arc::from(format!("{} 处变更", file.hunk_count))
    };

    let header = build_diff_detail_header(&file.path, view_staged, badge_text);

    let detail = if file.is_binary {
        empty_state("二进制文件不支持行级差异预览")
            .compact(true)
            .into_any()
    } else if file.hunks.is_empty() {
        empty_state("该文件暂无行级差异内容")
            .compact(true)
            .into_any()
    } else {
        let mapped_hunks = map_diff_hunks(&file.hunks);
        let layout = if is_split {
            DiffLayout::Split
        } else {
            DiffLayout::Unified
        };
        let mut diff_view = if view_staged {
            DiffView::new(mapped_hunks)
                .review_actions(DiffReviewActions::HunkOnly)
                .allow_accept(false)
                .reject_label("取消暂存块")
                .layout(layout)
        } else {
            DiffView::new(mapped_hunks)
                .review_actions(DiffReviewActions::HunkOnly)
                .accept_label("暂存块")
                .reject_label("还原块")
                .layout(layout)
        };
        {
            let style_layout = diff_view.style.layout_mut();
            style_layout.flex_grow = Some(1.0);
            style_layout.flex_shrink = Some(1.0);
        }
        let diff_file_path = file.path.clone();
        bind_target(
            widget(diff_view).on_cx(move |_, event: &DiffEvent, cx| match event {
                DiffEvent::LayoutChanged { layout } => {
                    let want_split = *layout == DiffLayout::Split;
                    if store.shell().diff_split_layout().get_untracked() != want_split {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::ToggleDiffLayout,
                        ));
                    }
                }
                DiffEvent::HunkAccepted { hunk } => {
                    if !view_staged {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::GitStageHunk {
                                path: diff_file_path.clone(),
                                hunk_index: *hunk,
                            },
                        ));
                    }
                }
                DiffEvent::HunkRejected { hunk } => {
                    if view_staged {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            CodingMsg::GitUnstageHunk {
                                path: diff_file_path.clone(),
                                hunk_index: *hunk,
                            },
                        ));
                    } else {
                        cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                            ShellMsg::RequestConfirm(PendingConfirmAction::GitRevertHunk {
                                path: diff_file_path.clone(),
                                hunk_index: *hunk,
                            }),
                        ));
                    }
                }
                DiffEvent::LineAccepted { .. } | DiffEvent::LineRejected { .. } => {}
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
    .children((header, detail))
}

pub(crate) fn map_diff_hunks(hunks: &[DiffHunkRow]) -> Arc<[DiffHunk]> {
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
            DiffHunk::new(hunk.header.as_str(), lines)
        })
        .collect();
    Arc::from(mapped)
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

fn build_git_branches_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let header = widget(
        Stack::bar(0.0)
            .gap_step(SpacingStep::Sm)
            .align(AlignSpec::Center)
            .padding_step(SpacingStep::Xl, SpacingStep::Sm)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("本地与远端分支")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Text),
        ),
        widget(Stack::spacer()),
        widget(
            Button::new("刷新")
                .kind(ButtonKind::Subtle)
                .size(ControlSize::Small)
                .icon(tabler::REFRESH),
        )
        .on_cx(|_, _: &Activate, cx| {
            cx.dispatch_program_all(DesktopMessage::from(CodingMsg::RefreshDiff));
        }),
    ));

    let body = widget(
        Stack::column(0.0)
            .gap_step(SpacingStep::Md)
            .padding_step(SpacingStep::Xl, SpacingStep::Md)
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((
        widget(
            Text::new("本地分支")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Muted),
        ),
        when(
            move || tools.git_branch_details().is_empty(),
            || empty_state("暂无本地分支").compact(true),
        ),
        tools
            .git_branch_details()
            .keyed(|b| b.name.clone())
            .each(|b| {
                let b_name = b.name().get_untracked();
                let switch_name = b_name.clone();
                let del_name = b_name.clone();
                let force_del_name = b_name.clone();
                let del_tid = format!("{}{}", target_ids::DIFF_BRANCH_DELETE_PREFIX, b_name);
                let is_cur = b.is_current().get_untracked();
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        widget(
                            Text::new(b_name.clone())
                                .role(TypeRole::Body)
                                .weight(if is_cur {
                                    TextWeight::Semibold
                                } else {
                                    TextWeight::Regular
                                })
                                .color(SemanticColorRole::Text),
                        ),
                        is_cur.then(|| {
                            status_badge("当前")
                                .tone(StatusTone::Success)
                                .compact(true)
                        }),
                        when(
                            move || !b.upstream().get().is_empty(),
                            move || {
                                status_badge(move || {
                                    let up = b.upstream().get();
                                    let a = b.ahead().get();
                                    let bh = b.behind().get();
                                    if b.gone().get() {
                                        Arc::<str>::from(format!("{up} (已失效)"))
                                    } else if a > 0 || bh > 0 {
                                        Arc::<str>::from(format!("{up} ↑{a} ↓{bh}"))
                                    } else {
                                        Arc::<str>::from(up)
                                    }
                                })
                                .tone(move || {
                                    if b.gone().get() {
                                        StatusTone::Warning
                                    } else {
                                        StatusTone::Neutral
                                    }
                                })
                                .compact(true)
                            },
                        ),
                        widget(Stack::spacer()),
                        (!is_cur).then(|| {
                            widget(
                                Button::new("切换")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::GitCheckoutBranch(switch_name.clone()),
                                ));
                            })
                        }),
                        (!is_cur).then(|| {
                            bind_target_dynamic(
                                widget(
                                    Button::new("删除")
                                        .kind(ButtonKind::Text)
                                        .size(ControlSize::Small),
                                )
                                .on_cx(move |_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        CodingMsg::RequestGitInlineConfirm {
                                            kind: String::from("delete_branch"),
                                            target: del_name.clone(),
                                        },
                                    ));
                                }),
                                del_tid,
                            )
                        }),
                        (!is_cur).then(|| {
                            widget(
                                Button::new("强删")
                                    .kind(ButtonKind::Text)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::RequestGitInlineConfirm {
                                        kind: String::from("force_delete_branch"),
                                        target: force_del_name.clone(),
                                    },
                                ));
                            })
                        }),
                    )),
                )
            })
            .container(widget(Stack::column(0.0).gap_step(SpacingStep::Xs))),
        divider(),
        widget(
            Text::new("远端分支")
                .role(TypeRole::Hint)
                .weight(TextWeight::Semibold)
                .color(SemanticColorRole::Muted),
        ),
        when(
            move || tools.git_remote_branches().is_empty(),
            || empty_state("暂无远端分支索引，可先执行 Fetch").compact(true),
        ),
        tools
            .git_remote_branches()
            .keyed(|rb| rb.name.clone())
            .each(|rb| {
                let full_name = rb.name().get_untracked();
                let checkout_name = full_name.clone();
                let commit_short: String = rb.commit().get_untracked().chars().take(8).collect();
                let tid = format!(
                    "{}{}",
                    target_ids::DIFF_REMOTE_BRANCH_CHECKOUT_PREFIX,
                    full_name
                );
                widget(outlined_item_card(SpacingStep::Sm)).children(
                    widget(
                        Stack::bar(0.0)
                            .gap_step(SpacingStep::Xs)
                            .wrap(true)
                            .align(AlignSpec::Center)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        status_badge(move || Arc::<str>::from(rb.remote().get()))
                            .tone(StatusTone::Info)
                            .compact(true),
                        widget(
                            Text::new(full_name)
                                .role(TypeRole::Body)
                                .color(SemanticColorRole::Text),
                        ),
                        (!commit_short.is_empty()).then(|| {
                            status_badge(Arc::<str>::from(commit_short))
                                .tone(StatusTone::Neutral)
                                .compact(true)
                        }),
                        widget(Stack::spacer()),
                        bind_target_dynamic(
                            widget(
                                Button::new("检出")
                                    .kind(ButtonKind::Subtle)
                                    .size(ControlSize::Small),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    CodingMsg::GitCheckoutRemoteBranch(checkout_name.clone()),
                                ));
                            }),
                            tid,
                        ),
                    )),
                )
            })
            .container(widget(Stack::column(0.0).gap_step(SpacingStep::Xs))),
    ));

    widget(
        Stack::fill_column(0.0)
            .min_width(LengthSpec::Px(0.0))
            .min_height(LengthSpec::Px(0.0)),
    )
    .children((
        header,
        divider(),
        widget(vertical_fill_scroll("Git 分支列表")).children(body),
    ))
}
