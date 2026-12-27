//! A memory as it is now, or its versions in place of that.

use std::sync::Arc;

use lilia_contracts::{
    ConversationId, MemoryAuthor, MemoryState, MemoryVersion, ProductMemory, ProjectId,
};
use lilia_product::{MemoryPlace, visible_line};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, Computed, IntoView, Store, StorePath, button, chip, computed, dynamic, each,
    inline_edit_field, node_ref, select, signal, switch, text_area, text_input, untrack, when,
    widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, ChipDismissed, FlexWrap, IconButton,
    LengthSpec, PopoverAlignment, PopoverPlacement, SelectChanged, SelectOption, SemanticColorRole,
    Stack, Text, TextChanged, ToggleChanged, View, ViewContext,
};

use crate::messages::{DesktopMessage, MemoryMsg, ShellMsg};
use crate::panels::project_page::date_field::moment_label;
use crate::panels::project_page::new_task::field;
use crate::panels::project_page::parts::{
    column, conflict_note, deleted_note, detail_frame, detail_top, focus_on_mount, footer, hint,
    name, row, unsaved_note, with_footer,
};
use crate::panels::project_page::version_history::{FieldChange, History, Kind, build_history};
use crate::store::{
    MemoriesStoreStoreFields, MemoryDraft, MemoryForm, NEW_MEMORY, ShellStoreStoreFields,
    WorkbenchStore, WorkbenchStoreStoreFields, edit_memory, find_memory, has_too_many_always,
    memory_source, place_name, today,
};
use crate::target_ids::{self, bind_target};

const FIELD_GAP_PX: f32 = 14.0;
const TAG_INPUT_WIDTH_PX: f32 = 112.0;
const THIS: &str = "这条记忆";

fn send<V: View>(cx: &mut ViewContext<'_, V>, message: impl Into<DesktopMessage>) {
    cx.dispatch_program_all(message.into());
}

/// One mounted detail always shows the same memory.
#[derive(Clone)]
struct Shown {
    store: Store<WorkbenchStore>,
    key: Arc<str>,
    /// As it is stored.
    memory: Computed<Option<ProductMemory>>,
    draft: Computed<Option<MemoryDraft>>,
    is_new: bool,
}

impl Shown {
    /// Runs `read` on what the fields show.
    fn read<T: Default>(&self, read: impl Fn(&MemoryForm) -> T) -> T {
        self.draft.with(|draft| match draft {
            Some(draft) => read(&draft.form),
            None => self.memory.with(|memory| {
                let memory = memory.as_ref();
                memory
                    .map(|memory| read(&MemoryForm::of(memory)))
                    .unwrap_or_default()
            }),
        })
    }

    fn can_edit(&self) -> bool {
        if self.is_new {
            let is_sent = |draft: &MemoryDraft| draft.sent.is_some();
            return !self.draft.with(|draft| draft.as_ref().is_some_and(is_sent));
        }
        self.memory.with(Option::is_some)
    }

    fn edit(&self, edit: impl FnOnce(&mut MemoryForm)) {
        edit_memory(self.store, &self.key, |draft| edit(&mut draft.form));
    }
}

pub(super) fn build_memory(store: Store<WorkbenchStore>, key: &str) -> AnyView {
    if key.is_empty() {
        return ().into_any();
    }
    let key: Arc<str> = Arc::from(key);
    let memories = store.memories();
    let memory = {
        let key = Arc::clone(&key);
        computed(move || find_memory(store, &key))
    };
    let draft = {
        let key = Arc::clone(&key);
        computed(move || memories.drafts().with(|drafts| drafts.get(&*key).cloned()))
    };
    let shown = Shown {
        store,
        is_new: &*key == NEW_MEMORY,
        key,
        memory,
        draft,
    };
    dynamic(
        move || memories.history().with(Option::is_some),
        move |history| {
            if *history {
                build_versions(&shown).into_any()
            } else {
                build_current(&shown).into_any()
            }
        },
    )
    .into_any()
}

fn title_of(memory: Option<&ProductMemory>) -> String {
    let title = memory.map(|memory| memory.content.title.clone());
    title.unwrap_or_default()
}

/// Who wrote a version, and when.
fn written(version: &MemoryVersion, when: &str) -> String {
    let author = match version.author {
        MemoryAuthor::Manual => "你",
        MemoryAuthor::Agent => "代理",
        author => memory_source(author),
    };
    format!("{author} · {when}")
}

fn changes(current: &MemoryVersion, chosen: &MemoryVersion) -> Vec<FieldChange> {
    let (now, then) = (&current.content, &chosen.content);
    let fields = [
        ("标题", now.title.clone(), then.title.clone()),
        ("内容", now.text.clone(), then.text.clone()),
        ("标签", now.tags.join("、"), then.tags.join("、")),
    ];
    let changed = fields.into_iter().filter(|(_, now, then)| now != then);
    changed
        .map(|(field, before, after)| FieldChange {
            field,
            before,
            after,
        })
        .collect()
}

fn build_versions(shown: &Shown) -> impl IntoView + use<> {
    let (store, memory) = (shown.store, shown.memory);
    let history = History {
        shown: store.memories().history(),
        kind: Kind {
            this: THIS,
            written,
            changes,
            read: || MemoryMsg::ReadVersions.into(),
            close: || MemoryMsg::CloseHistory.into(),
            restore: |id| MemoryMsg::Restore(id).into(),
        },
        // Who wrote it is told by the list of versions.
        current: computed(move || {
            memory.with(|memory| {
                let memory = memory.as_ref()?;
                Some(MemoryVersion {
                    number: memory.version,
                    content: memory.content.clone(),
                    author: memory.origin,
                    conversation_id: None,
                    created_at: memory.updated_at,
                    restored_from: None,
                    merged: Vec::new(),
                })
            })
        }),
        today: computed(move || today(store)),
    };
    build_history(
        history,
        build_top(shown, widget(hint()).value("版本历史")),
        move || memory.with(|memory| title_of(memory.as_ref())),
    )
}

fn build_top<L: IntoView>(shown: &Shown, leading: L) -> impl IntoView + use<L> {
    let memory = shown.memory;
    let key = Arc::clone(&shown.key);
    let state = move || memory.with(|memory| memory.as_ref().map(|memory| memory.state));
    let menu = dynamic(state, move |state| {
        let Some(state) = *state else {
            return ().into_any();
        };
        let id = key.to_string();
        bind_target(
            widget(
                ActionMenu::new()
                    .trigger_icon(tabler::DOTS, "更多操作")
                    .trigger_kind(ButtonKind::Ghost)
                    .compact_trigger(true)
                    .placement(PopoverPlacement::Bottom)
                    .alignment(PopoverAlignment::End),
            )
            .with(move |menu| {
                if state != MemoryState::Archived {
                    let id = id.clone();
                    menu.add(bind_target(
                        widget(ActionMenuItem::new("归档").leading(tabler::ARCHIVE)).on_cx(
                            move |_, _: &Activate, cx| {
                                send(cx, set_state(&id, MemoryState::Archived));
                            },
                        ),
                        target_ids::MEMORY_ARCHIVE,
                    ));
                }
                menu.add(bind_target(
                    widget(
                        ActionMenuItem::new("删除")
                            .leading(tabler::TRASH)
                            .danger(true),
                    )
                    .on_cx(move |_, _: &Activate, cx| {
                        send(cx, MemoryMsg::Delete(id.clone()));
                    }),
                    target_ids::MEMORY_DELETE,
                ));
            }),
            target_ids::MEMORY_MENU,
        )
        .into_any()
    });
    detail_top(leading, menu, |cx| send(cx, MemoryMsg::Close))
}

fn set_state(id: &str, state: MemoryState) -> MemoryMsg {
    MemoryMsg::SetState {
        id: id.to_owned(),
        state,
    }
}

fn build_current(shown: &Shown) -> impl IntoView + use<> {
    let (store, memory, draft) = (shown.store, shown.memory, shown.draft);
    let is_new = shown.is_new;
    let today = computed(move || today(store));
    let version = move || {
        memory.with(|memory| {
            let memory = memory.as_ref()?;
            let id = memory.id.as_str();
            let written = store.memories().origin().with(|origin| {
                let origin = origin.as_ref().filter(|origin| origin.id == id)?;
                let current = Some(&origin.current).filter(|one| one.number == memory.version)?;
                Some(written(
                    current,
                    &moment_label(current.created_at, today.get()),
                ))
            });
            let number = format!("版本 {}", memory.version);
            Some(match written {
                Some(written) => format!("{number} · {written}"),
                None => number,
            })
        })
    };
    let title = move || {
        if is_new {
            return String::from("新增记忆");
        }
        let kept = || {
            draft.with(|draft| {
                let base = draft.as_ref().and_then(|draft| draft.base.as_ref());
                title_of(base)
            })
        };
        let stored = memory.with(|memory| memory.is_some().then(|| title_of(memory.as_ref())));
        stored.unwrap_or_else(kept)
    };
    let fields = widget(column(FIELD_GAP_PX)).children((
        build_title(shown),
        build_text(shown),
        field("范围", build_place(shown)),
        field("标签", build_tags(shown)),
        build_always(shown),
        build_source(shown),
    ));
    let leading = widget(hint().truncating())
        .min_width(LengthSpec::Px(0.0))
        .flex_shrink(1.0)
        .value(move || version().unwrap_or_default());
    with_footer(
        detail_frame(
            "记忆详情",
            build_top(shown, leading),
            (name(title), build_notes(shown), fields),
        ),
        build_footer(shown),
    )
}

fn build_title(shown: &Shown) -> impl IntoView + use<> {
    let (read, state, typed) = (shown.clone(), shown.clone(), shown.clone());
    let node = node_ref();
    if shown.is_new {
        focus_on_mount(node);
    }
    field(
        "标题",
        bind_target(
            text_input()
                .label("标题")
                .value(move || read.read(|form| form.content.title.clone()))
                .bind(move |input| input.read_only = !state.can_edit())
                .on(move |text: &TextChanged| {
                    let text = text.value.to_string();
                    typed.edit(|form| form.content.title = text);
                }),
            target_ids::MEMORY_TITLE,
        )
        .node_ref(node),
    )
}

fn build_text(shown: &Shown) -> impl IntoView + use<> {
    let (read, state, typed) = (shown.clone(), shown.clone(), shown.clone());
    field(
        "内容",
        bind_target(
            text_area()
                .label("内容")
                .value(move || read.read(|form| form.content.text.clone()))
                .bind(move |area| {
                    area.auto_grow = Some((4, 16));
                    area.read_only = !state.can_edit();
                })
                .on(move |text: &TextChanged| {
                    let text = text.value.to_string();
                    typed.edit(|form| form.content.text = text);
                }),
            target_ids::MEMORY_TEXT,
        ),
    )
}

/// Everywhere, a project or a conversation, as the value of a choice.
fn place_value(place: &MemoryPlace) -> String {
    match place {
        MemoryPlace::Global => String::from("global"),
        MemoryPlace::Project(id) => format!("project:{}", id.as_str()),
        MemoryPlace::Conversation(id) => format!("conversation:{}", id.as_str()),
    }
}

/// Where the memory can apply. The conversation that is open is offered beside its own.
fn places(shown: &Shown) -> Vec<(MemoryPlace, String)> {
    let shell = shown.store.shell();
    let own = shown.memory.with(|memory| {
        let place = memory.as_ref().and_then(|one| MemoryForm::of(one).place);
        place.or_else(|| shown.read(|form| form.place.clone()))
    });
    let mut places = vec![(MemoryPlace::Global, String::from("全局"))];
    shell.projects().with(|projects| {
        places.extend(projects.iter().filter_map(|project| {
            let id = ProjectId::new(&project.id).ok()?;
            Some((MemoryPlace::Project(id), project.name.clone()))
        }));
    });
    if let Ok(open) = ConversationId::new(shell.active_conversation_id().get()) {
        places.push((MemoryPlace::Conversation(open), String::from("当前会话")));
    }
    if let Some(own) = own
        && !places.iter().any(|(place, _)| *place == own)
    {
        let name = place_name(shown.store, Some(&own));
        places.push((own, name));
    }
    places
}

fn build_place(shown: &Shown) -> impl IntoView + use<> {
    let (offered, read, state, chosen) =
        (shown.clone(), shown.clone(), shown.clone(), shown.clone());
    let options = move || {
        let places = places(&offered).into_iter();
        let options = places.map(|(place, name)| SelectOption::new(place_value(&place), name));
        options.collect::<Vec<_>>()
    };
    widget(Stack::row(0.0).width(LengthSpec::Fill)).children(bind_target(
        select()
            .label("范围")
            .placeholder("项目已删除")
            .options(options)
            .value(move || {
                let value = read.read(|form| form.place.as_ref().map(place_value));
                value.map(Arc::<str>::from)
            })
            .bind(move |select| {
                select.fit_options = true;
                select.disabled = !state.can_edit();
            })
            .on(move |changed: &SelectChanged| {
                let place = untrack(|| places(&chosen))
                    .into_iter()
                    .find(|(place, _)| place_value(place) == *changed.value);
                if let Some((place, _)) = place {
                    chosen.edit(|form| form.place = Some(place));
                }
            }),
        target_ids::MEMORY_PLACE,
    ))
}

fn build_tags(shown: &Shown) -> impl IntoView + use<> {
    let adding = signal(false);
    let tags = {
        let shown = shown.clone();
        computed(move || shown.read(|form| form.content.tags.clone()))
    };
    let chips = {
        let shown = shown.clone();
        each(tags, Clone::clone, move |tag| {
            let (state, edited, removed) = (shown.clone(), shown.clone(), tag.clone());
            chip(Arc::<str>::from(tag))
                .bind(move |chip| {
                    chip.dismissible = state.can_edit();
                    chip.close_label = Some(Arc::from("移除标签"));
                })
                .on(move |_: &ChipDismissed| {
                    edited.edit(|form| form.content.tags.retain(|tag| *tag != removed));
                })
        })
    };
    let (state, other) = (shown.clone(), shown.clone());
    let shown = shown.clone();
    let input = when(
        move || adding.get() && state.can_edit(),
        move || {
            let shown = shown.clone();
            bind_target(
                widget(Stack::row(0.0).width(LengthSpec::Px(TAG_INPUT_WIDTH_PX))),
                target_ids::MEMORY_NEW_TAG,
            )
            .children(
                inline_edit_field(String::new())
                    .placeholder("新标签")
                    .accessible_name("新标签")
                    .on_commit(move |tag| {
                        adding.set(false);
                        // As it will be stored.
                        let tag = visible_line(&tag).to_lowercase();
                        if !tag.is_empty() {
                            shown.edit(|form| {
                                let tags = &mut form.content.tags;
                                if let Err(at) = tags.binary_search(&tag) {
                                    tags.insert(at, tag);
                                }
                            });
                        }
                    })
                    .on_cancel(move || adding.set(false)),
            )
        },
    )
    .otherwise(move || {
        let other = other.clone();
        when(
            move || other.can_edit(),
            move || {
                bind_target(
                    widget(IconButton::tool(tabler::PLUS, "添加标签"))
                        .on(move |_: &Activate| adding.set(true)),
                    target_ids::MEMORY_ADD_TAG,
                )
            },
        )
    });
    widget(row(5.0).with_layout(|layout| layout.flex_wrap = FlexWrap::Wrap))
        .children((chips, input))
}

fn build_always(shown: &Shown) -> impl IntoView + use<> {
    let (store, key) = (shown.store, Arc::clone(&shown.key));
    let (read, state, typed) = (shown.clone(), shown.clone(), shown.clone());
    let own = shown.clone();
    let is_active = shown.memory;
    let has_too_many = computed(move || {
        let is_active = is_active.with(|memory| {
            let memory = memory.as_ref();
            memory.is_none_or(|memory| memory.state == MemoryState::Active)
        });
        let (always, place) = own.read(|form| (form.always, form.place.clone()));
        let all = store.memories().all();
        is_active && always && all.with(|all| has_too_many_always(all, &key, place.as_ref()))
    });
    widget(column(8.0)).children((
        widget(row(12.0)).children((
            widget(column(2.0).grow(1.0).shrink(1.0).width(LengthSpec::Px(0.0))).children((
                widget(Text::new("始终提供")),
                widget(hint().nowrap(false)).value("关闭时，只在与消息相关时提供"),
            )),
            bind_target(
                switch("")
                    .checked(move || read.read(|form| form.always))
                    .bind(move |switch| {
                        switch.accessible_name = Some(Arc::from("始终提供"));
                        switch.disabled = !state.can_edit();
                    })
                    .on(move |changed: &ToggleChanged| {
                        let checked = changed.checked;
                        typed.edit(|form| form.always = checked);
                    }),
                target_ids::MEMORY_ALWAYS,
            ),
        )),
        when(
            move || has_too_many.get(),
            || {
                widget(hint().nowrap(false).color(SemanticColorRole::Warning))
                    .value("始终提供的记忆超过 8 条，每条消息只提供其中 8 条")
            },
        ),
    ))
}

/// The conversation it came from, as long as that is there.
fn build_source(shown: &Shown) -> impl IntoView + use<> {
    let (store, key) = (shown.store, Arc::clone(&shown.key));
    let source = move || {
        let id = store.memories().origin().with(|origin| {
            let origin = origin.as_ref().filter(|origin| *origin.id == *key)?;
            Some(origin.conversation.as_ref()?.as_str().to_owned())
        })?;
        let conversations = store.shell().conversations();
        let is_there = conversations.with(|rows| rows.iter().any(|row| row.id == id));
        is_there.then_some(id)
    };
    dynamic(source, |source| {
        let Some(id) = source.clone() else {
            return ().into_any();
        };
        widget(Stack::row(0.0))
            .children(bind_target(
                button("打开来源会话")
                    .kind(ButtonKind::Subtle)
                    .icon(tabler::MESSAGE)
                    .on_cx(move |_, _: &Activate, cx| {
                        send(cx, ShellMsg::SelectConversation(id.clone()));
                    }),
                target_ids::MEMORY_SOURCE,
            ))
            .into_any()
    })
}

/// What the user has to know or decide about the memory before its content.
fn build_notes(shown: &Shown) -> impl IntoView + use<> {
    #[derive(Clone, PartialEq)]
    enum Note {
        None,
        Conflict(String),
        Unsaved(String),
        Deleted,
    }
    let (memory, draft, is_new) = (shown.memory, shown.draft, shown.is_new);
    let note = move || {
        let Some(draft) = draft.get() else {
            return Note::None;
        };
        match (memory.get(), &draft.failed) {
            (None, _) if !is_new => Note::Deleted,
            (Some(current), _) if draft.conflicts_with(&current) => {
                Note::Conflict(draft.conflict_text(&current))
            }
            (_, Some(reason)) => Note::Unsaved(format!("{reason}。{}", draft.unsaved_text())),
            _ => Note::None,
        }
    };
    let key = Arc::clone(&shown.key);
    dynamic(note, move |note| {
        let (first, second) = (key.to_string(), key.to_string());
        let drop = move || MemoryMsg::DropEdits(second.clone());
        match note {
            Note::None => ().into_any(),
            Note::Conflict(text) => conflict_note(
                "这条记忆刚在别处被修改",
                text.clone(),
                move || MemoryMsg::KeepEdits(first.clone()),
                drop,
            )
            .into_any(),
            Note::Unsaved(text) => {
                unsaved_note(text.clone(), move || MemoryMsg::Save(first.clone()), drop).into_any()
            }
            Note::Deleted => deleted_note("这条记忆已被删除", drop).into_any(),
        }
    })
}

fn build_footer(shown: &Shown) -> impl IntoView + use<> {
    let (memory, draft, is_new) = (shown.memory, shown.draft, shown.is_new);
    let state = move || {
        let text = draft.with(|draft| {
            let draft = draft.as_ref()?;
            if draft.sent.is_some() {
                return Some("正在保存…");
            }
            let conflicts = memory.with(|memory| {
                let current = memory.as_ref();
                current.is_some_and(|current| draft.conflicts_with(current))
            });
            // The note about it may be out of view.
            let problem = conflicts
                .then_some("有新的修改")
                .or_else(|| draft.problem());
            problem.or_else(|| draft.is_edited().then_some("未保存"))
        });
        text.unwrap_or_default().to_owned()
    };
    let can_save = computed(move || {
        memory.with(|memory| {
            let can_save = |draft: &MemoryDraft| draft.can_save(memory.as_ref());
            draft.with(|draft| draft.as_ref().is_some_and(can_save))
        })
    });
    let is_sent = computed(move || {
        draft.with(|draft| draft.as_ref().is_some_and(|draft| draft.sent.is_some()))
    });
    let takes_focus = shown.store.memories().history_button_takes_focus();
    let key = Arc::clone(&shown.key);
    when(
        move || is_new || memory.with(Option::is_some),
        move || {
            let key = key.to_string();
            let others = if is_new {
                bind_target(
                    button("取消")
                        .kind(ButtonKind::Ghost)
                        .disabled(move || is_sent.get())
                        .on_cx(|_, _: &Activate, cx| send(cx, MemoryMsg::CancelNew)),
                    target_ids::MEMORY_CANCEL,
                )
                .into_any()
            } else {
                let node = node_ref();
                if takes_focus.get_untracked() {
                    takes_focus.set(false);
                    focus_on_mount(node);
                }
                let id = key.clone();
                (
                    build_state(memory),
                    bind_target(
                        button("版本历史").kind(ButtonKind::Ghost).on_cx(
                            move |_, _: &Activate, cx| {
                                send(cx, MemoryMsg::OpenHistory(id.clone()));
                            },
                        ),
                        target_ids::MEMORY_HISTORY,
                    )
                    .node_ref(node),
                )
                    .into_any()
            };
            widget(footer(Stack::row(8.0).align(AlignSpec::Center))).children((
                widget(hint().truncating())
                    .flex_shrink(1.0)
                    .min_width(LengthSpec::Px(0.0))
                    .value(state),
                widget(Stack::spacer()),
                others,
                bind_target(
                    button(if is_new { "创建" } else { "保存" })
                        .kind(ButtonKind::Primary)
                        .disabled(move || !can_save.get())
                        .on_cx(move |_, _: &Activate, cx| {
                            send(cx, MemoryMsg::Save(key.clone()));
                        }),
                    target_ids::MEMORY_SAVE,
                ),
            ))
        },
    )
}

/// Stops the use of the memory or goes on with it.
fn build_state(memory: Computed<Option<ProductMemory>>) -> impl IntoView {
    let state = move || memory.with(|memory| memory.as_ref().map(|memory| memory.state));
    let label = move || match state() {
        Some(MemoryState::Disabled) => String::from("启用"),
        Some(MemoryState::Archived) => String::from("恢复"),
        _ => String::from("停用"),
    };
    bind_target(
        button(label)
            .kind(ButtonKind::Ghost)
            .on_cx(move |_, _: &Activate, cx| {
                let seen = untrack(|| {
                    memory.with(|memory| {
                        let memory = memory.as_ref()?;
                        Some((memory.id.as_str().to_owned(), memory.state))
                    })
                });
                if let Some((id, state)) = seen {
                    let next = match state {
                        MemoryState::Active => MemoryState::Disabled,
                        _ => MemoryState::Active,
                    };
                    send(cx, set_state(&id, next));
                }
            }),
        target_ids::MEMORY_STATE,
    )
}
