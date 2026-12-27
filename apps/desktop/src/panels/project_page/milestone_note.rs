//! What an agent last wrote about how a milestone is going, and what that rests on.

use std::sync::Arc;

use lilia_contracts::{MilestoneNote, MilestoneNoteTask};
use lilia_product::{NoteState, note_state};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    El, IntoView, Store, StorePath, button, callout, computed, css, dynamic, each, signal, when,
    widget,
};
use nana_ui::runtime::{
    Activate, Button, IconGlyph, LengthSpec, LineHeightSpec, SemanticColorRole, Stack, StatusTone,
    Text, WhiteSpaceSpec,
};

use super::date_field::moment_label;
use super::dependencies::{RelatedTask, related_task_at};
use super::milestone_detail::Shown;
use super::parts::{CHEVRON_PX, TEXT_LINE_PX, column, hint, link_row, row, section_heading};
use super::send;
use crate::messages::{MilestoneMsg, ShellMsg};
use crate::store::{
    ProjectPageStoreStoreFields, ShellStoreStoreFields, WorkbenchStore, WorkbenchStoreStoreFields,
    tasks_of,
};
use crate::target_ids::{self, bind_target};

const LINK_HEIGHT_PX: f32 = 28.0;

pub(super) fn build_note(shown: &Shown) -> impl IntoView + use<> {
    let page = shown.store.project_page();
    let (editable, today) = (shown.editable, shown.today);
    let note = {
        let id = Arc::clone(&shown.id);
        computed(move || {
            let notes = page.milestone_notes();
            notes.with(|all| {
                let mut all = all.iter();
                all.find(|note| note.milestone_id.as_str() == &*id).cloned()
            })
        })
    };
    let has_tasks = {
        let id = Arc::clone(&shown.id);
        computed(move || {
            let tasks = page.tasks();
            tasks.with(|all| tasks_of(&id, all).next().is_some())
        })
    };
    let shown = shown.clone();
    when(
        move || note.with(Option::is_some) || editable.get() && has_tasks.get(),
        move || {
            let shown = shown.clone();
            widget(column(8.0)).children((
                widget(row(0.0)).children((
                    section_heading(|| String::from("进展说明")),
                    widget(Stack::spacer()),
                    widget(hint()).value(move || {
                        let at = note.with(|note| note.as_ref().map(|note| note.created_at));
                        at.map(|at| moment_label(at, today.get()))
                            .unwrap_or_default()
                    }),
                )),
                dynamic(
                    move || note.get(),
                    move |note| match note {
                        Some(note) => build_content(&shown, note.clone()).into_any(),
                        None => widget(Stack::row(0.0))
                            .children(ask_button(
                                &shown,
                                button("让代理说明进展").icon(tabler::MESSAGE),
                            ))
                            .into_any(),
                    },
                ),
            ))
        },
    )
}

fn ask_button(shown: &Shown, button: El<Button>) -> impl IntoView + use<> {
    let starting = shown.store.project_page().starting();
    let (own, asked) = (Arc::clone(&shown.id), Arc::clone(&shown.id));
    bind_target(
        button
            .kind(ButtonKind::Subtle)
            .disabled(move || starting.with(|ids| ids.contains(&*own)))
            .on_cx(move |_, _: &Activate, cx| {
                send(cx, MilestoneMsg::ExplainProgress(asked.to_string()));
            }),
        target_ids::MILESTONE_NOTE_ASK,
    )
}

fn build_content(shown: &Shown, note: MilestoneNote) -> impl IntoView + use<> {
    let tasks = shown.store.project_page().tasks();
    let (editable, overview) = (shown.editable, shown.overview);
    let note = Arc::new(note);
    let state = {
        let note = Arc::clone(&note);
        computed(move || {
            overview.with(|shown| {
                shown.as_ref().map_or(NoteState::Current, |shown| {
                    tasks.with(|tasks| note_state(&note, &shown.milestone, tasks))
                })
            })
        })
    };
    let asked = shown.clone();
    let outdated = dynamic(
        move || (state.get(), editable.get()),
        move |&(state, editable)| {
            let text = match state {
                NoteState::Current => return ().into_any(),
                NoteState::TasksChanged => "任务已有变化，这份说明可能不准",
                NoteState::MilestoneChanged => "里程碑已有变化，这份说明可能不准",
            };
            let warning = callout(tabler::ALERT_TRIANGLE, StatusTone::Warning, text)
                .css(css! { align-items: center; });
            if editable {
                let again = ask_button(&asked, button("重新说明"));
                warning.trailing(again).into_any()
            } else {
                warning.into_any()
            }
        },
    );
    let mut text = Text::new(note.text.clone());
    let layout = text.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.white_space = WhiteSpaceSpec::PreWrap;
    layout.line_height = Some(LineHeightSpec::Absolute(TEXT_LINE_PX));
    layout.theme.line_height = None;
    let text = widget(text).bind(move |text| {
        let outdated = state.get() != NoteState::Current;
        text.style
            .set_foreground(outdated.then_some(SemanticColorRole::Muted));
    });
    widget(column(8.0)).children((outdated, text, build_basis(shown, note)))
}

fn build_basis(shown: &Shown, note: Arc<MilestoneNote>) -> impl IntoView + use<> {
    let store = shown.store;
    let is_open = signal(false);
    let label = format!("依据：{} 个任务", note.tasks.len());
    let head = {
        let shown_label = label.clone();
        bind_target(
            widget(link_row(String::new(), LINK_HEIGHT_PX, 0.0))
                .bind(move |item| {
                    let how = if is_open.get() { "收起" } else { "展开" };
                    item.label = format!("{label}，{how}");
                })
                .content(widget(row(6.0)).children((
                    widget(hint().color(SemanticColorRole::Accent)).value(shown_label),
                    dynamic(
                        move || is_open.get(),
                        |&open| {
                            let icon = if open {
                                tabler::CHEVRON_UP
                            } else {
                                tabler::CHEVRON_DOWN
                            };
                            widget(
                                IconGlyph::new(icon)
                                    .size(CHEVRON_PX)
                                    .role(SemanticColorRole::Accent)
                                    .decorative(),
                            )
                        },
                    ),
                )))
                .on(move |_: &Activate| is_open.set(!is_open.get_untracked())),
            target_ids::MILESTONE_NOTE_BASIS,
        )
    };
    let body = when(
        move || is_open.get(),
        move || {
            let tasks = store.project_page().tasks();
            let noted = Arc::clone(&note);
            let rows = computed(move || {
                tasks.with(|tasks| {
                    let row = |noted: &MilestoneNoteTask| {
                        let task = tasks.iter().find(|task| task.id == noted.id);
                        task.map_or_else(
                            || RelatedTask::deleted(noted.id.as_str(), &noted.title),
                            |task| RelatedTask::with_waiting(task, tasks),
                        )
                    };
                    noted.tasks.iter().map(row).collect::<Vec<_>>()
                })
            });
            widget(column(0.0)).children((
                each(rows, Clone::clone, move |task| {
                    let target = target_ids::milestone_note_task_target_id(&task.id);
                    related_task_at(store, task, target)
                }),
                build_source(store, note.conversation_id.as_str().to_owned()),
            ))
        },
    );
    widget(column(0.0)).children((head, body))
}

/// The conversation the note was written in, while it exists.
fn build_source(store: Store<WorkbenchStore>, id: String) -> impl IntoView {
    let title = {
        let id = id.clone();
        move || {
            store.shell().conversations().with(|rows| {
                let row = rows.iter().find(|row| row.id == id);
                row.map(|row| row.title.clone())
            })
        }
    };
    dynamic(title, move |title| {
        let Some(title) = title else {
            return ().into_any();
        };
        let label = format!("来自会话：{title}");
        let id = id.clone();
        bind_target(
            widget(link_row(label.clone(), LINK_HEIGHT_PX, 0.0))
                .content(widget(hint().truncating()).value(label))
                .on_cx(move |_, _: &Activate, cx| {
                    send(cx, ShellMsg::SelectConversation(id.clone()));
                }),
            target_ids::MILESTONE_NOTE_SOURCE,
        )
        .into_any()
    })
}
