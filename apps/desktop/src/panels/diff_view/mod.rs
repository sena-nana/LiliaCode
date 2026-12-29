mod branches;
mod conversation;
mod detail;
mod files_list;
mod history;

use std::sync::Arc;

use nana_ui::icons_tabler as tabler;
use nana_ui::path::display_path;
use nana_ui::runtime::view::{
    AnyView, IntoView, SplitPaneElExt, Store, StoreList, StorePath, callout, divider, dynamic,
    empty_state, segmented_option, status_badge, text_input, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, Checkbox, ControlSize, DiffEvent,
    DiffHunk, DiffLayout, DiffLine, DiffReviewActions, DiffView, FlexWrap, IconButton, JustifySpec,
    LengthSpec, ListItem, ListItemRole, NodeStyle, PathText, PointerEventsSpec, PopoverAlignment,
    PopoverPlacement, ScrollAxes, ScrollView, SegmentedOptionChosen, Select, SelectChanged,
    SelectOption, SemanticColorRole, SplitPane, SplitPaneModel, Stack, StatusTone, Text, TextArea,
    TextSubmitted, ToggleChanged,
};
use nana_ui::theme::{SpacingRole, SpacingStep, TextWeight, ThemeExpr, ThemeToken, TypeRole};
use nana_ui::{ButtonKind, SplitAxis};

use crate::messages::{CodingMsg, DesktopMessage, PendingConfirmAction, ShellMsg};
use crate::panels::{
    PANEL_INSET_X, compact_single_line_segmented, needs_project, panel_toolbar, reason_when,
    surface_item_card,
};
use crate::store::{
    ChangeView, ChangesStoreStoreFields, DiffFileRow, DiffHunkRow, GitBranchDetailRowStoreFields,
    GitConflictEntryRowStoreFields, GitLogEntryRowStoreFields, GitRemoteBranchRowStoreFields,
    GitStashEntryRowStoreFields, GitStatusEntryRowStoreFields, GitStoreStoreFields,
    GitWorktreeRowStoreFields, ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, WorkbenchTab, shown_change_view,
};
use crate::target_ids::{self, bind_target, bind_target_dynamic};

const NAME_COMMIT: &str = "先填写提交说明";
const NOT_A_REPOSITORY: &str = "这个项目不是 Git 仓库";
pub(super) const WIDE_DIFF_THRESHOLD_PX: u32 = 580;
pub(super) const WIDE_DIFF_LIST_WIDTH_PX: f32 = 220.0;
pub(super) const COMPACT_DIFF_LIST_HEIGHT_PX: f32 = 176.0;
pub(super) const BRANCH_SELECT_MAX_WIDTH_PX: f32 = 148.0;

use branches::{build_git_branches_view, build_git_worktrees_view};
use conversation::{
    build_conversation_changes_detail, build_conversation_changes_footer,
    build_conversation_changes_list,
};
use detail::build_diff_detail_pane;
pub(crate) use detail::map_diff_hunks;
use files_list::build_diff_files_list;
use history::{build_git_log_view, build_git_stashes_view};

pub fn build_diff_view(store: Store<WorkbenchStore>) -> impl IntoView {
    let tools = store.tools();
    let on_changes_tab = move || {
        let tab = tools.git().diff_subtab().get();
        tab.is_empty() || tab == "changes"
    };
    let scope_option = move |label: &'static str, view: ChangeView, target| {
        bind_target(
            segmented_option(label)
                .selected(move || shown_change_view(store) == view)
                .on_cx(move |_, _: &SegmentedOptionChosen, cx| {
                    cx.dispatch_program_all(DesktopMessage::from(CodingMsg::SetChangeView(view)));
                }),
            target,
        )
    };
    let mut toolbar = panel_toolbar("代码变更工具栏");
    toolbar.style.layout_mut().flex_wrap = FlexWrap::Wrap;
    let toolbar = widget(toolbar).children((
        when(
            move || on_changes_tab() && !store.shell().active_conversation_id().get().is_empty(),
            move || {
                compact_single_line_segmented("变更范围").children((
                    scope_option(
                        "本会话",
                        ChangeView::Conversation,
                        target_ids::DIFF_SCOPE_CONVERSATION,
                    ),
                    scope_option(
                        "上一轮",
                        ChangeView::LastTurn,
                        target_ids::DIFF_SCOPE_LAST_TURN,
                    ),
                    scope_option(
                        "整个仓库",
                        ChangeView::Repository,
                        target_ids::DIFF_SCOPE_REPOSITORY,
                    ),
                ))
            },
        ),
        widget(trailing_controls()).children((
            when(
                move || tools.git().git_is_repo().get(),
                move || {
                    bind_target(
                        widget(
                            ActionMenu::new()
                                .trigger_tool(
                                    tabler::GIT_PULL_REQUEST,
                                    "Git 工具",
                                    ButtonKind::Ghost,
                                )
                                .accessible_name("Git 工具与视图菜单")
                                .placement(PopoverPlacement::Bottom)
                                .alignment(PopoverAlignment::End),
                        )
                        .children((
                            bind_target(
                                widget(
                                    ActionMenuItem::new("拉取远端索引").leading(tabler::REFRESH),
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
                                    ActionMenuItem::new("拉取并合并").leading(tabler::ARROW_DOWN),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        CodingMsg::GitPull,
                                    ));
                                }),
                                target_ids::DIFF_GIT_PULL,
                            ),
                            bind_target(
                                widget(ActionMenuItem::new("推送至远端").leading(tabler::ARROW_UP))
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                CodingMsg::GitPush,
                                            ),
                                        );
                                    }),
                                target_ids::DIFF_GIT_PUSH,
                            ),
                            bind_target(
                                widget(
                                    ActionMenuItem::new("推送并设置上游分支")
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
                                move || !tools.git().git_conflicts().is_empty(),
                                || {
                                    widget(
                                        ActionMenuItem::new("继续变基")
                                            .leading(tabler::PLAYER_PLAY),
                                    )
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::GitRebaseContinue,
                                            ));
                                        },
                                    )
                                },
                            ),
                            bind_target(
                                widget(
                                    ActionMenuItem::new("暂存当前更改").leading(tabler::ARCHIVE),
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
                                    ActionMenuItem::new("恢复最新暂存")
                                        .leading(tabler::ARCHIVE_OFF),
                                )
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(crate::messages::DesktopMessage::from(
                                        ShellMsg::RequestConfirm(
                                            PendingConfirmAction::GitStashPop(None),
                                        ),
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
                                widget(ActionMenuItem::new("分支列表").leading(tabler::GIT_FORK))
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::SetDiffSubtab("branches"),
                                        ));
                                    }),
                                target_ids::DIFF_SUBTAB_BRANCHES,
                            ),
                            bind_target(
                                widget(ActionMenuItem::new("提交历史").leading(tabler::HISTORY))
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                CodingMsg::SetDiffSubtab("log"),
                                            ),
                                        );
                                    }),
                                target_ids::DIFF_SUBTAB_LOG,
                            ),
                            bind_target(
                                widget(ActionMenuItem::new("暂存列表").leading(tabler::LIST))
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                CodingMsg::SetDiffSubtab("stashes"),
                                            ),
                                        );
                                    }),
                                target_ids::DIFF_SUBTAB_STASHES,
                            ),
                            bind_target(
                                widget(ActionMenuItem::new("工作树").leading(tabler::FOLDERS))
                                    .on_cx(|_, _: &Activate, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                CodingMsg::SetDiffSubtab("worktrees"),
                                            ),
                                        );
                                    }),
                                target_ids::DIFF_SUBTAB_WORKTREES,
                            ),
                        )),
                        target_ids::DIFF_REMOTE_MENU,
                    )
                },
            ),
            bind_target(
                widget(IconButton::tool(tabler::REFRESH, "刷新变更"))
                    .disabled(move || store.shell().active_project_id().get().is_empty())
                    .disabled_reason(move || needs_project(store))
                    .on_cx(|_, _: &Activate, cx| {
                        cx.dispatch_program_all(DesktopMessage::from(CodingMsg::RefreshDiff));
                    }),
                target_ids::DIFF_REFRESH,
            ),
        )),
    ));

    let repository_bar = when(
        move || !on_changes_tab() || shown_change_view(store) == ChangeView::Repository,
        move || {
            let branch_control = dynamic(
                move || {
                    (
                        tools.git().git_is_repo().get(),
                        tools.git().git_branch().get(),
                        tools.git().git_branches().get(),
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
                    if !current_branch.is_empty()
                        && !branch_names.iter().any(|b| b == current_branch)
                    {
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
                        move || tools.git().git_is_repo().get(),
                        move || {
                            bind_target(
                                status_badge(move || {
                                    let upstream = tools.git().git_upstream().get();
                                    let ahead = tools.git().git_ahead().get();
                                    let behind = tools.git().git_behind().get();
                                    if upstream.is_empty() {
                                        Arc::<str>::from("无上游")
                                    } else if ahead == 0 && behind == 0 {
                                        Arc::<str>::from("已同步")
                                    } else {
                                        Arc::<str>::from(format!("↑{ahead} ↓{behind}"))
                                    }
                                })
                                .tone(move || {
                                    if tools.git().git_upstream().get().is_empty() {
                                        StatusTone::Neutral
                                    } else if tools.git().git_ahead().get() > 0
                                        || tools.git().git_behind().get() > 0
                                    {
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

            widget(
                Stack::bar(0.0)
                    .wrap(true)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(PANEL_INSET_X, SpacingStep::Xs)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                branch_control,
                widget(Stack::spacer()),
                when(
                    move || {
                        let tab = tools.git().diff_subtab().get();
                        tab.is_empty() || tab == "changes"
                    },
                    move || {
                        compact_single_line_segmented("代码变更视图").children((
                            bind_target(
                                segmented_option("未暂存")
                                    .selected(move || !tools.git().diff_view_staged().get())
                                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                CodingMsg::SetDiffViewStaged(false),
                                            ),
                                        );
                                    }),
                                target_ids::DIFF_VIEW_UNSTAGED,
                            ),
                            bind_target(
                                segmented_option("已暂存")
                                    .selected(move || tools.git().diff_view_staged().get())
                                    .on_cx(|_, _: &SegmentedOptionChosen, cx| {
                                        cx.dispatch_program_all(
                                            crate::messages::DesktopMessage::from(
                                                CodingMsg::SetDiffViewStaged(true),
                                            ),
                                        );
                                    }),
                                target_ids::DIFF_VIEW_STAGED,
                            ),
                        ))
                    },
                ),
                when(
                    move || {
                        let tab = tools.git().diff_subtab().get();
                        !tab.is_empty() && tab != "changes"
                    },
                    move || {
                        bind_target(
                            widget(
                                Button::new("← 代码变更")
                                    .kind(ButtonKind::Ghost)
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
            ))
        },
    );

    let new_branch_bar = when(
        move || tools.git().git_is_repo().get() && tools.git().new_branch_form_open().get(),
        move || {
            widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .padding_step(PANEL_INSET_X, SpacingStep::Sm)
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
                        .model(tools.git().draft_new_branch_name())
                        .on_cx(move |_, _: &TextSubmitted, cx| {
                            if !tools
                                .git()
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
                    .disabled(move || tools.git().draft_new_branch_name().get().trim().is_empty())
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
            .git()
            .git_entries()
            .get()
            .iter()
            .any(|e| e.bucket == "Staged")
    };
    let commit_blocked = move || {
        if !has_staged_files() && !tools.git().git_commit_amend().get() {
            return Arc::from("先暂存要提交的文件");
        }
        let message = tools.git().draft_commit_message().get();
        reason_when(message.trim().is_empty(), NAME_COMMIT)
    };

    let commit_bar = when(
        move || {
            tools.git().git_is_repo().get()
                && on_changes_tab()
                && shown_change_view(store) == ChangeView::Repository
        },
        move || {
            dynamic(
                move || {
                    tools.git().diff_commit_expanded().get()
                        || tools.git().git_commit_amend().get()
                        || tools.git().draft_commit_message().get().contains('\n')
                },
                move |&expanded| {
                    if !expanded {
                        let compact_row = Stack::row(0.0)
                            .gap_step(SpacingStep::Xs)
                            .align(AlignSpec::Center)
                            .width(LengthSpec::Fill)
                            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0));
                        return widget(compact_row)
                            .children((
                                bind_target(
                                    text_input()
                                        .label("提交说明")
                                        .placeholder("输入提交说明...")
                                        .value(move || tools.git().draft_commit_message().get())
                                        .on_cx(move |_, ev: &nana_ui::runtime::TextChanged, _| {
                                            tools
                                                .git()
                                                .draft_commit_message()
                                                .set(ev.value.to_string());
                                        })
                                        .on_cx(move |_, _: &TextSubmitted, cx| {
                                            let can_commit = !tools
                                                .git()
                                                .draft_commit_message()
                                                .get_untracked()
                                                .trim()
                                                .is_empty()
                                                && (has_staged_files()
                                                    || tools
                                                        .git()
                                                        .git_commit_amend()
                                                        .get_untracked());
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
                                            .kind(ButtonKind::Ghost)
                                            .size(ControlSize::Small)
                                            .with_tooltip("AI 生成提交信息"),
                                    )
                                    .disabled(move || tools.git().git_commit_generating().get())
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::GitGenerateCommitMessage,
                                            ));
                                        },
                                    ),
                                    target_ids::DIFF_COMMIT_AI_GEN,
                                ),
                                bind_target(
                                    widget(
                                        IconButton::new(
                                            tabler::ARROWS_MAXIMIZE,
                                            "展开多行提交说明",
                                        )
                                        .kind(ButtonKind::Ghost)
                                        .size(ControlSize::Small)
                                        .with_tooltip("展开多行说明与修订选项"),
                                    )
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::ToggleDiffCommitExpanded,
                                            ));
                                        },
                                    ),
                                    target_ids::DIFF_COMMIT_EXPAND,
                                ),
                                bind_target(
                                    widget(
                                        Button::new("提交")
                                            .kind(ButtonKind::Primary)
                                            .size(ControlSize::Small)
                                            .icon(tabler::GIT_COMMIT),
                                    )
                                    .disabled(move || !commit_blocked().is_empty())
                                    .disabled_reason(commit_blocked)
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::GitCommitChanges,
                                            ));
                                        },
                                    ),
                                    target_ids::DIFF_COMMIT_SUBMIT,
                                ),
                            ))
                            .into_any();
                    }

                    let mut commit_editor =
                        TextArea::new(tools.git().draft_commit_message().get_untracked())
                            .accessible_name("提交说明输入框")
                            .placeholder("输入提交说明（支持多行，第一行为主题句）...");
                    {
                        let layout = commit_editor.style.layout_mut();
                        layout.width = Some(LengthSpec::Fill);
                        layout.min_width = Some(LengthSpec::Px(0.0));
                        layout.theme.min_height = Some(
                            ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(2.2),
                        );
                        layout.theme.max_height = Some(
                            ThemeExpr::from(ThemeToken::Control(ControlSize::Large)).scaled(3.6),
                        );
                    }
                    widget(
                        Stack::column(0.0)
                            .gap_step(SpacingStep::Xs)
                            .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                            .min_width(LengthSpec::Px(0.0)),
                    )
                    .children((
                        bind_target(
                            widget(commit_editor).model(tools.git().draft_commit_message()),
                            target_ids::DIFF_COMMIT_INPUT,
                        ),
                        widget(
                            Stack::bar(0.0)
                                .wrap(true)
                                .gap_step(SpacingStep::Xs)
                                .align(AlignSpec::Center)
                                .min_width(LengthSpec::Px(0.0)),
                        )
                        .children((
                            bind_target(
                                widget(Checkbox::new("修订上次提交", false))
                                    .checked(move || tools.git().git_commit_amend().get())
                                    .on_cx(|_, _: &ToggleChanged, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            CodingMsg::ToggleGitCommitAmend,
                                        ));
                                    }),
                                target_ids::DIFF_COMMIT_AMEND,
                            ),
                            widget(trailing_controls()).children((
                                bind_target(
                                    widget(
                                        IconButton::new(tabler::ARROWS_MINIMIZE, "收起提交栏")
                                            .kind(ButtonKind::Ghost)
                                            .size(ControlSize::Small)
                                            .with_tooltip("收起为单行提交栏"),
                                    )
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::ToggleDiffCommitExpanded,
                                            ));
                                        },
                                    ),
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
                                        if tools.git().git_commit_generating().get() {
                                            String::from("生成中...")
                                        } else {
                                            String::from("AI 生成")
                                        }
                                    })
                                    .disabled(move || tools.git().git_commit_generating().get())
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(DesktopMessage::from(
                                                CodingMsg::GitGenerateCommitMessage,
                                            ));
                                        },
                                    ),
                                    target_ids::DIFF_COMMIT_AI_GEN,
                                ),
                                bind_target(
                                    widget(
                                        Button::new("提交")
                                            .kind(ButtonKind::Primary)
                                            .size(ControlSize::Small)
                                            .icon(tabler::GIT_COMMIT),
                                    )
                                    .disabled(move || !commit_blocked().is_empty())
                                    .disabled_reason(commit_blocked)
                                    .on_cx(
                                        |_, _: &Activate, cx| {
                                            cx.dispatch_program_all(
                                                crate::messages::DesktopMessage::from(
                                                    CodingMsg::GitCommitChanges,
                                                ),
                                            );
                                        },
                                    ),
                                    target_ids::DIFF_COMMIT_SUBMIT,
                                ),
                            )),
                        )),
                    ))
                    .into_any()
                },
            )
        },
    );

    let inline_confirm_banner = when(
        move || !tools.git().pending_git_confirm_kind().get().is_empty(),
        move || {
            let kind = tools.git().pending_git_confirm_kind().get();
            let target = tools.git().pending_git_confirm_target().get();
            let prompt_text = match kind.as_str() {
                "delete_branch" => format!("确认删除本地分支「{target}」？"),
                "force_delete_branch" => {
                    format!("确认强制删除未合并分支「{target}」？此操作不可撤销。")
                }
                "drop_stash" => format!("确认丢弃暂存条目 #{target}？"),
                "remove_worktree" => {
                    let force = tools.git().git_worktree_force_remove().get();
                    let unsaved = tools.git().pending_git_confirm_unsaved().get();
                    let unsaved = crate::app::unsaved_files_note(&unsaved).unwrap_or_default();
                    if force {
                        format!("确认强制移除工作树 {target}？{unsaved}")
                    } else {
                        format!("确认移除工作树 {target}？{unsaved}")
                    }
                }
                "merge_abort" => String::from("确认中止当前合并并恢复合并前状态？"),
                _ => format!("确认执行操作：{kind}？"),
            };
            let actions = widget(
                Stack::row(0.0)
                    .gap_step(SpacingRole::Buttons)
                    .align(AlignSpec::Center),
            )
            .children((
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
            ));
            widget(
                Stack::row(0.0)
                    .padding_step(PANEL_INSET_X, SpacingStep::Sm)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children(
                callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, prompt_text).actions(actions),
            )
        },
    );

    let body_area = dynamic(
        move || {
            (
                tools.git().diff_subtab().get(),
                shown_change_view(store) == ChangeView::Repository,
            )
        },
        move |(subtab, repository)| match subtab.as_str() {
            "branches" => build_git_branches_view(store).into_any(),
            "log" => build_git_log_view(store).into_any(),
            "stashes" => build_git_stashes_view(store).into_any(),
            "worktrees" => build_git_worktrees_view(store).into_any(),
            _ if *repository => build_diff_changes_split(store).into_any(),
            _ => build_changes_split(
                store,
                move || build_conversation_changes_list(store).into_any(),
                move || build_conversation_changes_detail(store).into_any(),
            )
            .into_any(),
        },
    )
    .grow();

    widget(Stack::fill_column(0.0).min_width(LengthSpec::Px(0.0))).children((
        toolbar,
        repository_bar,
        divider(),
        new_branch_bar,
        inline_confirm_banner,
        body_area,
        divider(),
        commit_bar,
        when(
            move || on_changes_tab() && shown_change_view(store) != ChangeView::Repository,
            move || build_conversation_changes_footer(store),
        ),
    ))
}

/// Controls at the end of a bar, also when they wrap below the rest of it.
fn trailing_controls() -> Stack {
    Stack::row(0.0)
        .gap_step(SpacingStep::Xs)
        .align(AlignSpec::Center)
        .justify(JustifySpec::End)
        .grow(1.0)
}

fn build_diff_changes_split(store: Store<WorkbenchStore>) -> impl IntoView {
    build_changes_split(
        store,
        move || build_diff_files_list(store).into_any(),
        move || build_diff_detail_pane(store).into_any(),
    )
}

fn build_changes_split(
    store: Store<WorkbenchStore>,
    list: impl Fn() -> AnyView + Send + 'static,
    detail: impl Fn() -> AnyView + Send + 'static,
) -> impl IntoView {
    let shell = store.shell();
    dynamic(
        move || shell.inspector_width_px().get() >= WIDE_DIFF_THRESHOLD_PX,
        move |is_wide| {
            let list_el = list();
            let detail_el = detail();
            if *is_wide {
                let split_model = SplitPaneModel::new(
                    SplitAxis::Horizontal,
                    WIDE_DIFF_LIST_WIDTH_PX,
                    160.0,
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
