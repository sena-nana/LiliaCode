//! Looks for one entry of a list, such as a task or a milestone, by its title.

use std::hash::Hash;

use lilia_contracts::TaskId;
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, El, IntoView, NodeRef, Signal, computed, dynamic, each, entity_ref, node_ref,
    on_mount, search_input, signal, untrack, use_context, when, widget,
};
use nana_ui::runtime::{
    Activate, ControlSize, Entity, IconGlyph, LengthSpec, ListItem, Popover, PopoverAlignment,
    PopoverPlacement, PopoverToggled, ScrollAxes, ScrollView, SemanticColorRole, SizeChanged,
    Stack, Text, TextInput,
};
use nana_ui::theme::{RadiusTier, TypeRole};

use super::parts::{column, hint, row};
use super::status_glyph;
use crate::messages::ProjectPageMsg;
use crate::panels::truncating_text;
use crate::store::{MilestoneChoice, TagChoice, TaskChoice};
use crate::target_ids::{self, bind_target};
use crate::view::DesktopDispatcher;

const PICKER_WIDTH_PX: f32 = 330.0;
const PICKER_LIST_MAX_PX: f32 = 280.0;
const CHOICE_HEIGHT_PX: f32 = 34.0;
const MARK_PX: f32 = 15.0;

/// What a picker offers.
pub(in crate::panels) trait Choice: Clone + Eq + Hash + Send + 'static {
    fn key(&self) -> &str;
    fn title(&self) -> &str;
    fn leading(&self) -> AnyView;
    fn note(&self) -> Option<&str> {
        None
    }
    fn can_choose(&self) -> bool {
        true
    }
    /// It is what holds now.
    fn is_chosen(&self) -> bool {
        false
    }
}

impl Choice for TaskChoice {
    fn key(&self) -> &str {
        self.id.as_str()
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn leading(&self) -> AnyView {
        status_glyph(self.status).into_any()
    }

    fn note(&self) -> Option<&str> {
        self.note.as_deref()
    }

    fn can_choose(&self) -> bool {
        self.can_choose
    }
}

impl Choice for MilestoneChoice {
    fn key(&self) -> &str {
        self.id.as_ref().map_or("none", |id| id.as_str())
    }

    fn title(&self) -> &str {
        &self.title
    }

    fn leading(&self) -> AnyView {
        choice_mark(self.chosen)
    }

    fn is_chosen(&self) -> bool {
        self.chosen
    }
}

impl Choice for TagChoice {
    fn key(&self) -> &str {
        self.tag.as_deref().unwrap_or_default()
    }

    fn title(&self) -> &str {
        self.tag.as_deref().unwrap_or("全部")
    }

    fn leading(&self) -> AnyView {
        choice_mark(self.chosen)
    }

    fn is_chosen(&self) -> bool {
        self.chosen
    }
}

pub(super) fn choice_mark(chosen: bool) -> AnyView {
    let mark = chosen.then(|| {
        widget(
            IconGlyph::new(tabler::CHECK)
                .size(MARK_PX)
                .role(SemanticColorRole::Accent)
                .decorative(),
        )
    });
    widget(Stack::row(0.0).width(LengthSpec::Px(MARK_PX)).shrink(0.0))
        .children(mark)
        .into_any()
}

pub(super) struct TaskPicker<F, C> {
    pub label: &'static str,
    pub target: &'static str,
    /// The tasks whose title contains the search, those that can be chosen first.
    pub choices: F,
    pub choose: C,
}

/// The list that opens below a button, with its search.
#[derive(Clone)]
pub(in crate::panels) struct ChoiceList<F, C> {
    pub label: &'static str,
    pub search_label: &'static str,
    pub search_target: &'static str,
    /// Said when there is nothing to choose from, and when the search finds nothing.
    pub nothing: &'static str,
    pub no_match: &'static str,
    pub choice_target: fn(&str) -> String,
    /// What the search finds, first what can be chosen.
    pub choices: F,
    pub choose: C,
}

/// How a popover with a list of choices looks, apart from its button.
pub(in crate::panels) fn picker_popover(alignment: PopoverAlignment) -> Popover {
    Popover::new()
        .compact_trigger(true)
        .placement(PopoverPlacement::Bottom)
        .alignment(alignment)
        .width(PICKER_WIDTH_PX)
        .padding(6.0)
}

/// Whether a surface is open, and what gives the focus back to its button once it ended by
/// a choice. After a press elsewhere the focus belongs there.
#[derive(Clone, Copy)]
pub(super) struct Opened {
    pub open: Signal<bool>,
    left: Signal<usize>,
    pub trigger: NodeRef,
}

impl Opened {
    pub fn new() -> Self {
        Self {
            open: signal(false),
            left: signal(0),
            trigger: node_ref(),
        }
    }

    pub fn close(self) {
        self.open.set(false);
        self.left.update(|left| *left += 1);
    }

    pub fn refocus(self) -> impl IntoView {
        dynamic(
            move || self.left.get(),
            move |left| {
                if *left > 0 {
                    on_mount(move |cx| {
                        if let Some(node) = self.trigger.get_untracked()
                            && let Some(document) = cx.world().document_of(node)
                        {
                            let _ = cx.focus_node(document, node);
                        }
                    });
                }
            },
        )
    }
}

pub(super) fn build_task_picker<F, C>(picker: TaskPicker<F, C>) -> impl IntoView + use<F, C>
where
    F: Fn(&str) -> Vec<TaskChoice> + Clone + Send + 'static,
    C: Fn(TaskId) -> ProjectPageMsg + Clone + Send + 'static,
{
    let dispatcher = use_context::<DesktopDispatcher>();
    let message = picker.choose;
    build_picker(
        widget(
            picker_popover(PopoverAlignment::End)
                .trigger_icon(tabler::PLUS, picker.label)
                .trigger_kind(ButtonKind::Ghost),
        ),
        picker.target,
        ChoiceList {
            label: "可以添加的任务",
            search_label: "搜索这个项目的任务",
            search_target: target_ids::TASK_DEPENDENCY_SEARCH,
            nothing: "没有可以添加的任务",
            no_match: "没有符合条件的任务",
            choice_target: target_ids::task_dependency_choice_target_id,
            choices: picker.choices,
            choose: move |choice: &TaskChoice| {
                if let Some(dispatcher) = &dispatcher {
                    dispatcher.dispatch(message(choice.id.clone()).into());
                }
            },
        },
    )
}

pub(in crate::panels) fn build_picker<I, F, C>(
    popover: El<Popover>,
    target: &'static str,
    list: ChoiceList<F, C>,
) -> impl IntoView + use<I, F, C>
where
    I: Choice,
    F: Fn(&str) -> Vec<I> + Clone + Send + 'static,
    C: Fn(&I) + Clone + Send + 'static,
{
    let opened = Opened::new();
    let open = opened.open;
    let content = when(move || open.get(), move || build_choices(&list, opened));
    let popover = bind_target(
        popover
            .node_ref(opened.trigger)
            .bind(move |popover| popover.open = open.get())
            .on(move |toggled: &PopoverToggled| {
                if open.get_untracked() != toggled.open {
                    open.set(toggled.open);
                }
            })
            .children(content),
        target,
    );
    (popover, opened.refocus())
}

fn build_choices<I, F, C>(picker: &ChoiceList<F, C>, opened: Opened) -> impl IntoView + use<I, F, C>
where
    I: Choice,
    F: Fn(&str) -> Vec<I> + Clone + Send + 'static,
    C: Fn(&I) + Clone + Send + 'static,
{
    let query = signal(String::new());
    let found = picker.choices.clone();
    let choices = computed(move || query.with(|search| found(search)));
    // Without a search the list starts at what holds now, so Enter changes nothing.
    let start = move || {
        untrack(|| {
            let chosen = choices.with(|choices: &Vec<I>| choices.iter().position(I::is_chosen));
            let searches = query.with(|search| !search.trim().is_empty());
            chosen.filter(|_| !searches).unwrap_or(0)
        })
    };
    let highlighted = signal(start());
    // They come before the others.
    let selectable =
        move || choices.with(|choices: &Vec<I>| choices.iter().filter(|c| c.can_choose()).count());
    let act = picker.choose.clone();
    let choose = move |choice: &I| {
        act(choice);
        opened.close();
    };
    let choice_target = picker.choice_target;
    let (nothing, no_match) = (picker.nothing, picker.no_match);
    let input = node_ref();
    let scroll = entity_ref::<ScrollView>();
    let choose_highlighted = choose.clone();
    let list = each(choices, Clone::clone, move |choice| {
        let own = choice.key().to_owned();
        let is_highlighted = move || {
            let at = highlighted.get();
            choices.with(|choices| choices.get(at).is_some_and(|other| other.key() == own))
        };
        let row = node_ref();
        // It has a place to scroll to.
        let placed = signal(false);
        let follow = {
            let is_highlighted = is_highlighted.clone();
            dynamic(
                move || is_highlighted().then(|| (highlighted.get(), query.get(), placed.get())),
                move |highlight| {
                    let Some((at, ..)) = *highlight else {
                        return;
                    };
                    on_mount(move |cx| {
                        let (Some(scroll), Some(row)) = (scroll.get(), row.get_untracked()) else {
                            return;
                        };
                        // The first one can be new and without a place yet.
                        let _ = if at == 0 {
                            cx.scroll_to(scroll, Default::default())
                        } else {
                            cx.scroll_into_view(scroll, row, 0.0)
                        };
                    });
                },
            )
        };
        (
            build_choice(
                choice,
                choice_target,
                (row, placed),
                is_highlighted,
                choose.clone(),
            ),
            follow,
        )
    });
    let search = bind_target(widget(row(0.0)), picker.search_target).children(
        search_input(query)
            .placeholder(picker.search_label)
            .accessible_name(picker.search_label)
            .clear_label("清空搜索")
            .size(ControlSize::Medium)
            .node_ref(input)
            .on_change(move |_| highlighted.set(start())),
    );
    on_mount(move |cx| {
        let Some(node) = input.get_untracked() else {
            return;
        };
        if let Some(document) = cx.world().document_of(node) {
            let _ = cx.focus_node(document, node);
        }
        // Later than the search field, whose own keys these replace.
        on_mount(move |cx| {
            let _ = cx.on_key(Entity::<TextInput>::from_stable_id(node), move |key| {
                if key.state != nana_ui::KeyState::Pressed {
                    return false;
                }
                let count = selectable();
                let at = highlighted.get_untracked();
                match key.logical.0.as_ref() {
                    "ArrowDown" => highlighted.set((at + 1).min(count.saturating_sub(1))),
                    "ArrowUp" => highlighted.set(at.saturating_sub(1)),
                    // Holding it must not take the choice back.
                    "Enter" if key.repeat => {}
                    "Enter" => {
                        let choice = choices.with(|choices| choices.get(at).cloned());
                        if let Some(choice) = choice.filter(I::can_choose) {
                            choose_highlighted(&choice);
                        }
                    }
                    _ => return false,
                }
                true
            });
        });
    });
    widget(column(4.0)).children((
        search,
        when(
            move || choices.with(Vec::is_empty),
            move || {
                widget(row(0.0).padding_xy(10.0, 8.0)).children(widget(hint()).value(move || {
                    String::from(if query.get().trim().is_empty() {
                        nothing
                    } else {
                        no_match
                    })
                }))
            },
        ),
        widget(
            ScrollView::new(ScrollAxes::Vertical)
                .label(picker.label)
                .with_layout(|layout| {
                    layout.width = Some(LengthSpec::Fill);
                    layout.min_width = Some(LengthSpec::Px(0.0));
                    layout.max_height = Some(LengthSpec::Px(PICKER_LIST_MAX_PX));
                }),
        )
        .entity_ref(scroll)
        .children(widget(column(0.0)).children(list)),
    ))
}

fn build_choice<I: Choice>(
    choice: I,
    target: fn(&str) -> String,
    (row, placed): (NodeRef, Signal<bool>),
    is_highlighted: impl Fn() -> bool + Send + 'static,
    choose: impl Fn(&I) + Send + 'static,
) -> impl IntoView {
    let refused = !choice.can_choose();
    let mut name = choice.title().to_owned();
    let state = choice.is_chosen().then_some("已选择");
    for more in choice.note().into_iter().chain(state) {
        name = format!("{name}，{more}");
    }
    let note = choice.note().map(str::to_owned);
    let mut item = ListItem::new(name).disabled(refused);
    item.auto_height = note.is_some();
    item.gap = 9.0;
    item.style.set_control_padding_x(None);
    item.style = item.style.clone().radius(RadiusTier::Md);
    let layout = item.style.layout_mut();
    layout.width = Some(LengthSpec::Fill);
    layout.min_width = Some(LengthSpec::Px(0.0));
    layout.min_height = Some(LengthSpec::Px(CHOICE_HEIGHT_PX));
    if note.is_some() {
        layout.padding_top = Some(LengthSpec::Px(5.0));
        layout.padding_bottom = Some(LengthSpec::Px(5.0));
    } else {
        layout.height = Some(LengthSpec::Px(CHOICE_HEIGHT_PX));
    }
    layout.padding_left = Some(LengthSpec::Px(10.0));
    layout.padding_right = Some(LengthSpec::Px(10.0));
    let note = note.map(|note| {
        widget(
            Text::new(note)
                .role(TypeRole::Hint)
                .color(SemanticColorRole::Muted),
        )
    });
    let title = truncating_text(choice.title().to_owned());
    let content = widget(
        Stack::column(0.0)
            .grow(1.0)
            .shrink(1.0)
            .width(LengthSpec::Px(0.0))
            .min_width(LengthSpec::Px(0.0)),
    )
    .children((title, note));
    let target = target(choice.key());
    bind_target(
        widget(item)
            .node_ref(row)
            .bind(move |item| item.selected = !refused && is_highlighted())
            .leading(choice.leading())
            .content(content)
            .on(move |_: &SizeChanged| {
                if !placed.get_untracked() {
                    placed.set(true);
                }
            })
            .on(move |_: &Activate| choose(&choice)),
        target,
    )
}
