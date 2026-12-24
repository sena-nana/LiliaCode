use std::sync::Arc;

use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    IntoView, Store, StorePath, callout, divider, dynamic, text_input, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, Button, ControlSize, IconGlyph, LengthSpec,
    MenuItemMark, NodeStyle, PopoverAlignment, PopoverPlacement, SemanticColorRole, Stack,
    StatusTone, Text, TextChanged,
};
use nana_ui::theme::{HAIRLINE, RadiusTier, SpacingRole, SpacingStep, TypeRole};

use crate::messages::{DesktopMessage, ParallelChoice, ShellMsg, WorkplaceMsg, WorktreeEnd};
use crate::store::{
    ComposerStoreStoreFields, ConversationStoreStoreFields, GitStoreStoreFields,
    ShellStoreStoreFields, ToolsStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    WorkbenchTab, Workplace, WorkplaceStoreStoreFields,
};
use crate::target_ids::{self, bind_target};

const TRIGGER_MAX_WIDTH_PX: f32 = 260.0;
const MENU_WIDTH_PX: f32 = 216.0;

/// Which directory the conversation works in, and what can be done about it.
pub(crate) fn build_workplace_menu(store: Store<WorkbenchStore>) -> impl IntoView {
    let place = store.conversation().workplace();
    let git = store.tools().git();
    let shell = store.shell();
    dynamic(
        move || {
            (
                place.kind().get(),
                !place.started().get() || place.kind().get() == Workplace::PlannedWorktree,
                !shell.active_project_id().get().is_empty() && git.git_is_repo().get(),
                git.git_has_commits().get(),
                !shell.active_project_id().get().is_empty(),
            )
        },
        move |&(kind, open, is_repo, has_commits, has_project)| {
            let nothing_to_offer = kind == Workplace::ProjectDirectory && !open && !is_repo;
            if !has_project || nothing_to_offer {
                return ().into_any();
            }
            let label = move || {
                let (name, branch) = match place.kind().get() {
                    Workplace::ProjectDirectory => ("当前目录", git.git_branch().get()),
                    Workplace::PlannedWorktree | Workplace::Worktree => {
                        ("独立工作树", place.branch().get())
                    }
                };
                let branch = branch.trim();
                if branch.is_empty() {
                    name.to_owned()
                } else {
                    format!("{name} · {branch}")
                }
            };
            let mut trigger_style = NodeStyle {
                foreground: Some(SemanticColorRole::Muted),
                ..NodeStyle::default()
            };
            {
                let layout = trigger_style.layout_mut();
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.max_width = Some(LengthSpec::Px(TRIGGER_MAX_WIDTH_PX));
                layout.flex_shrink = Some(1.0);
            }
            let icon = if kind == Workplace::ProjectDirectory {
                tabler::FOLDER
            } else {
                tabler::GIT_BRANCH
            };
            bind_target(
                widget(
                    ActionMenu::new()
                        .picker_trigger(Some(icon), "工作位置")
                        .trigger_kind(ButtonKind::Ghost)
                        .placement(PopoverPlacement::Top)
                        .alignment(PopoverAlignment::Start)
                        .width(MENU_WIDTH_PX)
                        .trigger_style(trigger_style),
                )
                .label(move || Arc::<str>::from(label()))
                .accessible_name(move || Arc::<str>::from(format!("工作位置：{}", label())))
                .with(move |menu| {
                    if open {
                        let choice = |label: &str, worktree: bool, target: &'static str| {
                            let mark = MenuItemMark::Radio(
                                worktree == (kind != Workplace::ProjectDirectory),
                            );
                            bind_target(
                                widget(ActionMenuItem::new(label.to_owned()))
                                    .bind(move |item| {
                                        item.mark = mark;
                                        item.disabled = worktree && !(is_repo && has_commits);
                                        if worktree && is_repo && !has_commits {
                                            const REASON: &str = "需要先有一次提交";
                                            item.hint = Some(REASON.into());
                                            item.accessible_name =
                                                format!("{}，{REASON}", item.label).into();
                                        }
                                    })
                                    .on_cx(move |_, _: &Activate, cx| {
                                        cx.dispatch_program_all(DesktopMessage::from(
                                            WorkplaceMsg::Choose { worktree },
                                        ));
                                    }),
                                target,
                            )
                        };
                        menu.add(choice("当前目录", false, target_ids::WORKPLACE_DIRECTORY));
                        menu.add(choice("独立工作树", true, target_ids::WORKPLACE_WORKTREE));
                        if is_repo {
                            menu.add(divider());
                        }
                    }
                    if is_repo {
                        menu.add(bind_target(
                            widget(ActionMenuItem::new("查看变更").leading(tabler::FILE_DIFF))
                                .on_cx(|_, _: &Activate, cx| {
                                    cx.dispatch_program_all(DesktopMessage::from(
                                        ShellMsg::SelectTab(WorkbenchTab::Diff),
                                    ));
                                }),
                            target_ids::WORKPLACE_SHOW_CHANGES,
                        ));
                    }
                    if kind == Workplace::Worktree {
                        let base = place.base_branch().get_untracked();
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new(format!("合入 {base}…"))
                                    .leading(tabler::GIT_MERGE),
                            )
                            .on_cx(|_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    WorkplaceMsg::OpenMerge,
                                ));
                            }),
                            target_ids::WORKPLACE_MERGE,
                        ));
                        menu.add(bind_target(
                            widget(
                                ActionMenuItem::new("删除工作树…")
                                    .leading(tabler::TRASH)
                                    .danger(true),
                            )
                            .on_cx(move |_, _: &Activate, cx| {
                                cx.dispatch_program_all(DesktopMessage::from(
                                    WorkplaceMsg::EndWorktree {
                                        conversation_id: shell
                                            .active_conversation_id()
                                            .get_untracked(),
                                        end: WorktreeEnd::Remove,
                                    },
                                ));
                            }),
                            target_ids::WORKPLACE_REMOVE_WORKTREE,
                        ));
                    }
                }),
                target_ids::STATUS_WORKPLACE,
            )
            .into_any()
        },
    )
}

/// What the next message will set up, while it can still be changed.
pub(super) fn build_planned_worktree_strip(store: Store<WorkbenchStore>) -> impl IntoView {
    let place = store.conversation().workplace();
    let git = store.tools().git();
    when(
        move || place.kind().get() == Workplace::PlannedWorktree,
        move || {
            let base = widget(
                Text::new("")
                    .role(TypeRole::Hint)
                    .color(SemanticColorRole::Text)
                    .nowrap(true),
            )
            .flex_shrink(0.0)
            .value(move || {
                let from = place.base_branch().get();
                let base = if from.is_empty() {
                    git.git_branch().get()
                } else {
                    from
                };
                if base.trim().is_empty() {
                    String::from("发送后新建工作树")
                } else {
                    format!("发送后从 {} 新建工作树", base.trim())
                }
            });
            let row = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingStep::Sm)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                widget(
                    IconGlyph::new(tabler::GIT_BRANCH)
                        .size_role(TypeRole::Hint)
                        .role(SemanticColorRole::Muted)
                        .decorative(),
                ),
                base,
                bind_target(
                    text_input()
                        .label("分支名")
                        .placeholder("分支名，留空时按会话内容命名")
                        .model(place.branch())
                        .on_cx(|_, event: &TextChanged, cx| {
                            cx.dispatch_program_all(DesktopMessage::from(WorkplaceMsg::SetBranch(
                                event.value.to_string(),
                            )));
                        }),
                    target_ids::WORKPLACE_BRANCH,
                )
                .flex_grow(1.0)
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0)),
            ));
            bind_target(
                widget(
                    Stack::column(0.0)
                        .gap_step(SpacingStep::Xs)
                        .padding_step(SpacingStep::Md, SpacingStep::Sm)
                        .surface(SemanticColorRole::Subtle)
                        .border(SemanticColorRole::BorderSoft, HAIRLINE)
                        .radius(RadiusTier::Md)
                        .width(LengthSpec::Percent(100.0))
                        .min_width(LengthSpec::Px(0.0)),
                ),
                target_ids::WORKPLACE_PLANNED,
            )
            .children((
                row,
                widget(
                    Text::new("不包含当前目录未提交的改动，也不包含依赖和本地配置文件。")
                        .role(TypeRole::Meta)
                        .color(SemanticColorRole::Muted),
                ),
            ))
        },
    )
}

/// Asks before a second conversation starts changing the same directory.
pub(super) fn build_parallel_card(store: Store<WorkbenchStore>) -> impl IntoView {
    let place = store.conversation().workplace();
    let git = store.tools().git();
    let choose = |choice: ParallelChoice| {
        move |_: &mut Button, _: &Activate, cx: &mut nana_ui::runtime::ViewContext<'_, Button>| {
            cx.dispatch_program_all(DesktopMessage::from(WorkplaceMsg::Parallel(choice)));
        }
    };
    dynamic(
        move || {
            let can_move = !place.started().get() && git.git_has_commits().get();
            let editing = store.conversation().composer().editing_user_turn_index();
            let can_wait = editing.get().is_none();
            place
                .parallel()
                .get()
                .map(|work| (work.title, can_move, can_wait))
        },
        move |parallel| {
            let Some((title, can_move, can_wait)) = parallel else {
                return ().into_any();
            };
            let can_move = *can_move;
            let message = if can_move {
                format!(
                    "“{title}”正在使用当前目录。两个会话同时修改同一份文件，可能互相覆盖。使用独立工作树时，改动会放在单独的分支，完成后再合入。"
                )
            } else {
                format!("“{title}”正在使用当前目录。两个会话同时修改同一份文件，可能互相覆盖。")
            };
            let actions = widget(
                Stack::bar(0.0)
                    .gap_step(SpacingRole::Buttons)
                    .align(AlignSpec::Center)
                    .min_width(LengthSpec::Px(0.0)),
            )
            .children((
                can_move.then(|| {
                    bind_target(
                        widget(
                            Button::new("使用独立工作树并发送")
                                .kind(ButtonKind::Primary)
                                .size(ControlSize::Small)
                                .icon(tabler::GIT_BRANCH),
                        )
                        .on_cx(choose(ParallelChoice::Worktree)),
                        target_ids::PARALLEL_USE_WORKTREE,
                    )
                }),
                bind_target(
                    widget(
                        Button::new("仍用当前目录")
                            .kind(ButtonKind::Subtle)
                            .size(ControlSize::Small),
                    )
                    .on_cx(choose(ParallelChoice::ProjectDirectory)),
                    target_ids::PARALLEL_USE_DIRECTORY,
                ),
                can_wait.then(|| {
                    bind_target(
                        widget(
                            Button::new("等它结束后发送")
                                .kind(ButtonKind::Text)
                                .size(ControlSize::Small),
                        )
                        .on_cx(choose(ParallelChoice::Wait)),
                        target_ids::PARALLEL_WAIT,
                    )
                }),
            ));
            callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, message)
                .actions(actions)
                .into_any()
        },
    )
}
