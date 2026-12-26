//! The picture of a diagram and, below it, its parts to edit.

use std::sync::Arc;

use lilia_contracts::{AssetContent, Diagram, DiagramEdge, DiagramNode};
use lilia_product::{AssetField, DIAGRAM_MAX_EDGES, DIAGRAM_MAX_NODES};
use nana_ui::ButtonKind;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::view::{
    AnyView, IntoView, NodeRef, Signal, StorePath, button, computed, dynamic, each, node_ref,
    on_mount, signal, text_area, text_input, when, widget,
};
use nana_ui::runtime::{
    ActionMenu, ActionMenuItem, Activate, AlignSpec, AppContext, LengthSpec, PopoverAlignment,
    PopoverPlacement, SemanticColorRole, Stack, Text, TextChanged,
};
use nana_ui::theme::{HAIRLINE, RadiusTier};

use super::asset_detail::{Shown, focus_on_mount, text_field};
use super::diagram_picture::{Picture, build_picture};
use super::new_task::field;
use super::parts::{column, hint, opened_field, row, section_heading, select_chip};
use super::picker::{Choice, ChoiceList, build_picker, picker_popover};
use super::send;
use crate::messages::AssetMsg;
use crate::panels::truncating_text;
use crate::store::{
    AssetsStoreStoreFields, DiagramPart, ProjectPageStoreStoreFields, WorkbenchStoreStoreFields,
    add_edge, add_node,
};
use crate::target_ids::{self, bind_target};

const ROW_HEIGHT_PX: f32 = 34.0;

/// Which part is open to edit.
#[derive(Clone, Copy)]
struct Editing {
    part: Signal<Option<DiagramPart>>,
    /// The part whose menu gets the focus once it is there again.
    left: Signal<Option<DiagramPart>>,
    add_node: NodeRef,
    add_edge: NodeRef,
}

impl Editing {
    fn is_open(self, part: &DiagramPart) -> bool {
        self.part.with(|open| open.as_ref() == Some(part))
    }

    fn leave(self) {
        self.left.set(self.part.get_untracked());
        self.part.set(None);
    }
}

impl Shown {
    pub(super) fn diagram<T: Default>(&self, read: impl Fn(&Diagram) -> T) -> T {
        self.read(|content, _| content.as_diagram().map(&read).unwrap_or_default())
    }

    fn edit_diagram<T>(&self, edit: impl FnOnce(&mut Diagram) -> T) -> Option<T> {
        let mut result = None;
        self.edit(|draft| {
            if let AssetContent::Diagram(diagram) = &mut draft.content {
                result = Some(edit(diagram));
            }
        });
        result
    }

    fn edit_node(&self, id: &str, edit: impl FnOnce(&mut DiagramNode)) {
        self.edit_diagram(|diagram| {
            if let Some(node) = diagram.nodes.iter_mut().find(|node| node.id == id) {
                edit(node);
            }
        });
    }
}

pub(super) fn build_diagram(shown: &Shown) -> impl IntoView + use<> {
    let editing = Editing {
        part: signal(None),
        left: signal(None),
        add_node: node_ref(),
        add_edge: node_ref(),
    };
    widget(column(20.0)).children((
        build_drawing(shown, editing),
        text_field(shown, AssetField::Title, target_ids::ASSET_TITLE, None),
        build_nodes(shown, editing),
        build_edges(shown, editing),
        text_field(shown, AssetField::Note, target_ids::DIAGRAM_NOTE, Some(2)),
        leave_gone_part(shown, editing),
    ))
}

/// Closes the fields of a part that others deleted. The focus they had goes to what adds one.
fn leave_gone_part(shown: &Shown, editing: Editing) -> impl IntoView + use<> {
    let read = shown.clone();
    let gone = move || {
        let part = editing.part.get()?;
        let is_there = read.diagram(|diagram| match &part {
            DiagramPart::Node(id) => diagram.node(id).is_some(),
            DiagramPart::Edge { .. } => diagram.edges.iter().any(|edge| part.is_edge(edge)),
        });
        (!is_there).then_some(part)
    };
    dynamic(gone, move |gone| {
        let Some(part) = gone.clone() else {
            return;
        };
        on_mount(move |cx: &mut AppContext| {
            // Moving an end of an edge makes it another one.
            if editing
                .part
                .with_untracked(|open| open.as_ref() != Some(&part))
            {
                return;
            }
            editing.part.set(None);
            let add = match part {
                DiagramPart::Node(_) => editing.add_node,
                DiagramPart::Edge { .. } => editing.add_edge,
            };
            if let Some(add) = add.get_untracked()
                && let Some(document) = cx.world().document_of(add)
                && cx.world().focused(document).is_none()
            {
                let _ = cx.focus_node(document, add);
            }
        });
    })
}

/// The node to look at first in the full size: what is edited, or the first one.
fn node_to_show(diagram: &Diagram, part: Option<&DiagramPart>) -> Option<String> {
    let edited = part.and_then(|part| match part {
        DiagramPart::Node(id) => diagram.node(id),
        DiagramPart::Edge { from, to } => diagram.node(from).or_else(|| diagram.node(to)),
    });
    let shown = edited.or_else(|| diagram.nodes.first());
    shown.map(|node| node.id.clone())
}

fn build_drawing(shown: &Shown, editing: Editing) -> impl IntoView + use<> {
    let assets = shown.store.project_page().assets();
    let read = shown.clone();
    let picture = computed(move || {
        let picture = read.diagram(|diagram| Some(Picture::of(diagram)));
        picture.unwrap_or(Picture::Nothing)
    });
    let is_drawn = move || picture.with(|picture| matches!(picture, Picture::Drawn { .. }));
    let asset = shown.asset;
    let is_outdated = computed(move || {
        let commit = asset.with(|asset| {
            let content = &asset.as_ref()?.current.content;
            content.as_diagram()?.commit.clone()
        });
        commit.is_some() && assets.outdated_commit().get() == commit
    });
    let own = shown.clone();
    let enlarge = move || {
        let part = editing.part.get_untracked();
        let node = own.diagram(|diagram| node_to_show(diagram, part.as_ref()));
        assets.enlarged().set(node);
    };
    let below = move || {
        let enlarge = enlarge.clone();
        when(
            move || is_drawn() || is_outdated.get(),
            move || {
                let enlarge = enlarge.clone();
                widget(row(8.0)).children((
                    when(
                        move || is_outdated.get(),
                        || widget(hint().truncating()).value("代码在这之后有新的提交"),
                    ),
                    widget(Stack::spacer()),
                    when(is_drawn, move || {
                        let enlarge = enlarge.clone();
                        bind_target(
                            button("放大")
                                .kind(ButtonKind::Ghost)
                                .icon(tabler::ARROWS_MAXIMIZE)
                                .on(move |_: &Activate| enlarge()),
                            target_ids::DIAGRAM_ENLARGE,
                        )
                    }),
                ))
            },
        )
    };
    when(
        move || picture.with(|picture| *picture != Picture::Nothing) || is_outdated.get(),
        move || {
            widget(column(6.0)).children((
                dynamic(
                    move || (picture.get(), editing.part.get()),
                    |(picture, part)| build_picture(picture, part.as_ref()),
                ),
                below(),
            ))
        },
    )
}

/// The heading of a list, the list and what adds to it.
fn section(
    heading: impl Fn() -> String + Send + 'static,
    list: impl IntoView,
    add: impl IntoView,
) -> impl IntoView {
    widget(column(4.0)).children((
        section_heading(heading),
        list,
        widget(Stack::row(0.0).with_layout(|layout| {
            // Its label stands below the names.
            layout.margin_left = Some(LengthSpec::Px(-10.0));
        }))
        .children(add),
    ))
}

fn add_button(
    label: &'static str,
    (target, node): (&'static str, NodeRef),
    can_add: impl Fn() -> bool + Send + 'static,
    add: impl Fn() + Send + 'static,
) -> impl IntoView {
    bind_target(
        button(label)
            .kind(ButtonKind::Ghost)
            .icon(tabler::PLUS)
            .disabled(move || !can_add())
            .on(move |_: &Activate| add()),
        target,
    )
    .node_ref(node)
}

fn build_nodes(shown: &Shown, editing: Editing) -> impl IntoView + use<> {
    let (count, read, listed) = (shown.clone(), shown.clone(), shown.clone());
    let (state, own) = (shown.clone(), shown.clone());
    let ids = computed(move || {
        read.diagram(|diagram| {
            let ids = diagram.nodes.iter().map(|node| node.id.clone());
            ids.collect::<Vec<_>>()
        })
    });
    section(
        move || format!("节点 · {}", count.diagram(|diagram| diagram.nodes.len())),
        each(ids, Clone::clone, move |id| {
            build_node(&listed, editing, id)
        })
        .container(widget(column(0.0))),
        add_button(
            "添加节点",
            (target_ids::DIAGRAM_ADD_NODE, editing.add_node),
            move || {
                let count = state.diagram(|diagram| diagram.nodes.len());
                state.can_edit() && count < DIAGRAM_MAX_NODES
            },
            move || editing.part.set(own.edit_diagram(add_node)),
        ),
    )
}

fn build_node(shown: &Shown, editing: Editing, id: String) -> impl IntoView + use<> {
    let part = DiagramPart::Node(id.clone());
    let own = part.clone();
    let shown = shown.clone();
    dynamic(
        move || editing.is_open(&own),
        move |is_open| {
            if *is_open {
                return build_node_editor(&shown, editing, &id).into_any();
            }
            let (read, id) = (shown.clone(), id.clone());
            let texts = move || {
                read.diagram(|diagram| {
                    let node = diagram.node(&id);
                    node.map(|node| {
                        let about = [&node.note, &node.path];
                        let about = about.into_iter().find(|text| !text.is_empty());
                        (node.name.clone(), about.cloned().unwrap_or_default())
                    })
                })
                .unwrap_or_default()
            };
            build_row(&shown, editing, part.clone(), texts)
        },
    )
}

/// `texts` are the name of the part and what is said about it.
fn build_row(
    shown: &Shown,
    editing: Editing,
    part: DiagramPart,
    texts: impl Fn() -> (String, String) + Clone + Send + 'static,
) -> AnyView {
    let (name, about, spoken) = (texts.clone(), texts.clone(), texts);
    let first_line = |text: String| text.lines().next().unwrap_or_default().to_owned();
    let name_text = move || {
        let name = name().0;
        if name.trim().is_empty() {
            String::from("没有名称")
        } else {
            name
        }
    };
    let node = node_ref();
    if editing
        .left
        .with_untracked(|left| left.as_ref() == Some(&part))
    {
        editing.left.set(None);
        focus_on_mount(node);
    }
    let (state, key) = (shown.clone(), Arc::clone(&shown.key));
    let target = target_ids::diagram_part_menu_target_id(&part);
    let menu = when(
        move || state.can_edit(),
        move || {
            let (opened, removed, key) = (part.clone(), part.clone(), key.to_string());
            let spoken = spoken.clone();
            let edit_target = target_ids::diagram_part_edit_target_id(&part);
            let remove_target = target_ids::diagram_part_remove_target_id(&part);
            bind_target(
                widget(
                    ActionMenu::new()
                        .trigger_icon(tabler::DOTS, "更多操作")
                        .trigger_kind(ButtonKind::Ghost)
                        .compact_trigger(true)
                        .placement(PopoverPlacement::Bottom)
                        .alignment(PopoverAlignment::End),
                )
                .bind(move |menu| {
                    let name = format!("“{}”的更多操作", spoken().0);
                    menu.popover.accessible_name = name.into();
                })
                .with(move |menu| {
                    menu.add(bind_target(
                        widget(ActionMenuItem::new("编辑").leading(tabler::PENCIL))
                            .on(move |_: &Activate| editing.part.set(Some(opened.clone()))),
                        edit_target,
                    ));
                    menu.add(bind_target(
                        widget(
                            ActionMenuItem::new("删除")
                                .leading(tabler::TRASH)
                                .danger(true),
                        )
                        .on_cx(move |_, _: &Activate, cx| {
                            let (key, part) = (key.clone(), removed.clone());
                            send(cx, AssetMsg::RemovePart { key, part });
                        }),
                        remove_target,
                    ));
                }),
                target.clone(),
            )
            .node_ref(node)
        },
    );
    widget(row(10.0).with_layout(|layout| {
        layout.min_height = Some(LengthSpec::Px(ROW_HEIGHT_PX));
    }))
    .children((
        widget(
            Stack::row(10.0)
                .align(AlignSpec::Center)
                .grow(1.0)
                .shrink(1.0)
                .width(LengthSpec::Px(0.0))
                .min_width(LengthSpec::Px(0.0)),
        )
        .children((
            truncating_text(name_text),
            widget(hint().truncating())
                .flex_shrink(1.0)
                .min_width(LengthSpec::Px(0.0))
                .value(move || first_line(about().1)),
        )),
        menu,
    ))
    .into_any()
}

/// What holds the fields of the part that is open.
fn editor_box() -> Stack {
    column(12.0)
        .surface(SemanticColorRole::Surface)
        .border(SemanticColorRole::BorderSoft, HAIRLINE)
        .radius(RadiusTier::Lg)
        .padding(12.0)
        .with_layout(|layout| {
            layout.margin_top = Some(LengthSpec::Px(4.0));
            layout.margin_bottom = Some(LengthSpec::Px(4.0));
        })
}

fn done(editing: Editing) -> impl IntoView {
    widget(row(0.0)).children((
        widget(Stack::spacer()),
        bind_target(
            button("完成")
                .kind(ButtonKind::Subtle)
                .on(move |_: &Activate| editing.leave()),
            target_ids::DIAGRAM_PART_DONE,
        ),
    ))
}

#[derive(Clone, Copy)]
enum NodeText {
    Name,
    Note,
    Path,
}

impl NodeText {
    fn of(self, node: &mut DiagramNode) -> &mut String {
        match self {
            Self::Name => &mut node.name,
            Self::Note => &mut node.note,
            Self::Path => &mut node.path,
        }
    }
}

fn build_node_editor(shown: &Shown, editing: Editing, id: &str) -> impl IntoView + use<> {
    let text = |which: NodeText| {
        let (shown, id) = (shown.clone(), id.to_owned());
        move || {
            shown.diagram(|diagram| {
                let mut node = diagram.node(&id).cloned().unwrap_or_default();
                std::mem::take(which.of(&mut node))
            })
        }
    };
    let typed = |which: NodeText| {
        let (shown, id) = (shown.clone(), id.to_owned());
        move |text: &TextChanged| {
            let text = text.value.to_string();
            shown.edit_node(&id, |node| *which.of(node) = text);
        }
    };
    let line = |which, label: &'static str, placeholder: &'static str, target| {
        let state = shown.clone();
        bind_target(
            text_input()
                .label(label)
                .placeholder(placeholder)
                .value(text(which))
                .bind(move |input| input.read_only = !state.can_edit())
                .on(typed(which)),
            target,
        )
    };
    let name = node_ref();
    let state = shown.clone();
    let fields = (
        field(
            "名称",
            line(NodeText::Name, "名称", "", target_ids::DIAGRAM_NODE_NAME).node_ref(name),
        ),
        field(
            "说明",
            bind_target(
                text_area()
                    .label("说明")
                    .placeholder("可选")
                    .value(text(NodeText::Note))
                    .bind(move |area| {
                        area.auto_grow = Some((2, 8));
                        area.read_only = !state.can_edit();
                    })
                    .on(typed(NodeText::Note)),
                target_ids::DIAGRAM_NODE_NOTE,
            ),
        ),
        field(
            "对应路径",
            line(
                NodeText::Path,
                "对应路径",
                "可选",
                target_ids::DIAGRAM_NODE_PATH,
            ),
        ),
        done(editing),
    );
    opened_field(editor_box(), name, fields)
}

fn build_edges(shown: &Shown, editing: Editing) -> impl IntoView + use<> {
    let (count, read, listed) = (shown.clone(), shown.clone(), shown.clone());
    let (state, own) = (shown.clone(), shown.clone());
    // By their place, so that one stays the same while its ends are chosen.
    let places = computed(move || {
        let count = read.diagram(|diagram| diagram.edges.len());
        (0..count).collect::<Vec<_>>()
    });
    section(
        move || format!("连线 · {}", count.diagram(|diagram| diagram.edges.len())),
        each(
            places,
            |place| *place,
            move |place| build_edge(&listed, editing, place),
        )
        .container(widget(column(0.0))),
        add_button(
            "添加连线",
            (target_ids::DIAGRAM_ADD_EDGE, editing.add_edge),
            move || {
                let (nodes, edges) =
                    state.diagram(|diagram| (diagram.nodes.len(), diagram.edges.len()));
                state.can_edit() && nodes > 0 && edges < DIAGRAM_MAX_EDGES
            },
            move || editing.part.set(own.edit_diagram(add_edge)),
        ),
    )
}

fn build_edge(shown: &Shown, editing: Editing, place: usize) -> impl IntoView + use<> {
    let read = shown.clone();
    let part = computed(move || {
        read.diagram(|diagram| diagram.edges.get(place).map(DiagramPart::of_edge))
    });
    let shown = shown.clone();
    dynamic(
        move || {
            let part = part.get();
            let is_open = part.as_ref().is_some_and(|part| editing.is_open(part));
            // The editor stays while the ends change.
            (is_open, part.filter(|_| !is_open))
        },
        move |(is_open, part)| {
            if *is_open {
                return build_edge_editor(&shown, editing, place).into_any();
            }
            let Some(part) = part.clone() else {
                return ().into_any();
            };
            let read = shown.clone();
            let texts = move || {
                read.diagram(|diagram| {
                    let edge = diagram.edges.get(place);
                    edge.map(|edge| {
                        let name = |id: &str| match diagram.node(id) {
                            Some(node) if !node.name.trim().is_empty() => node.name.clone(),
                            Some(_) => String::from("没有名称"),
                            None => String::from("未选择"),
                        };
                        let name = format!("{} → {}", name(&edge.from), name(&edge.to));
                        (name, edge.note.clone())
                    })
                })
                .unwrap_or_default()
            };
            build_row(&shown, editing, part, texts)
        },
    )
}

/// A node an edge can begin or end at.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct NodeChoice {
    id: String,
    name: String,
    chosen: bool,
    /// Another edge already joins the two.
    taken: bool,
}

impl Choice for NodeChoice {
    fn key(&self) -> &str {
        &self.id
    }

    fn title(&self) -> &str {
        &self.name
    }

    fn leading(&self) -> AnyView {
        super::picker::choice_mark(self.chosen)
    }

    fn note(&self) -> Option<&str> {
        self.taken.then_some("已经有这条连线")
    }

    fn can_choose(&self) -> bool {
        !self.taken
    }

    fn is_chosen(&self) -> bool {
        self.chosen
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    From,
    To,
}

impl End {
    fn of(self, edge: &mut DiagramEdge) -> &mut String {
        match self {
            Self::From => &mut edge.from,
            Self::To => &mut edge.to,
        }
    }

    /// The edge at `place` with this end at the node.
    fn moved(self, diagram: &Diagram, place: usize, node: &str) -> Option<DiagramEdge> {
        let mut edge = diagram.edges.get(place)?.clone();
        *self.of(&mut edge) = node.to_owned();
        Some(edge)
    }

    fn choices(self, diagram: &Diagram, place: usize, search: &str) -> Vec<NodeChoice> {
        let search = search.trim().to_lowercase();
        let now = diagram.edges.get(place).cloned().map(|mut edge| {
            let end: &mut String = self.of(&mut edge);
            std::mem::take(end)
        });
        let nodes = diagram.nodes.iter().filter(|node| {
            !node.name.trim().is_empty() && node.name.to_lowercase().contains(&search)
        });
        let mut choices: Vec<NodeChoice> = nodes
            .map(|node| {
                let moved = self.moved(diagram, place, &node.id);
                let mut others = diagram.edges.iter().enumerate();
                NodeChoice {
                    id: node.id.clone(),
                    name: node.name.clone(),
                    chosen: now.as_deref() == Some(&node.id),
                    taken: moved.is_some_and(|moved| {
                        others.any(|(at, edge)| at != place && edge.joins(&moved))
                    }),
                }
            })
            .collect();
        choices.sort_by_key(|choice| choice.taken);
        choices
    }
}

fn build_end(
    shown: &Shown,
    editing: Editing,
    place: usize,
    end: End,
    trigger: NodeRef,
) -> impl IntoView + use<> {
    let (label, target) = match end {
        End::From => ("起点", target_ids::DIAGRAM_EDGE_FROM),
        End::To => ("终点", target_ids::DIAGRAM_EDGE_TO),
    };
    let read = shown.clone();
    let name = computed(move || {
        let name = read.diagram(|diagram| {
            let edge = diagram.edges.get(place)?;
            let id = if end == End::From {
                &edge.from
            } else {
                &edge.to
            };
            diagram.node(id).map(|node| node.name.clone())
        });
        name.unwrap_or_else(|| String::from("选择节点"))
    });
    let (choices, own) = (shown.clone(), shown.clone());
    build_picker(
        widget(
            picker_popover(PopoverAlignment::Start)
                .trigger(label)
                .trigger_kind(ButtonKind::Subtle),
        )
        .node_ref(trigger)
        .bind(move |popover| {
            popover.accessible_name = format!("{label}：{}", name.get()).into();
        })
        .trigger(select_chip((), name)),
        target,
        ChoiceList {
            label,
            search_label: "搜索节点",
            search_target: target_ids::DIAGRAM_NODE_SEARCH,
            nothing: "还没有节点",
            no_match: "没有符合条件的节点",
            choice_target: target_ids::diagram_edge_choice_target_id,
            choices: move |search: &str| {
                choices.diagram(|diagram| end.choices(diagram, place, search))
            },
            choose: move |choice: &NodeChoice| {
                let moved = own.edit_diagram(|diagram| {
                    let moved = end.moved(diagram, place, &choice.id)?;
                    let part = DiagramPart::of_edge(&moved);
                    diagram.edges[place] = moved;
                    Some(part)
                });
                editing.part.set(moved.flatten());
            },
        },
    )
}

fn build_edge_editor(shown: &Shown, editing: Editing, place: usize) -> impl IntoView + use<> {
    let (read, typed, state) = (shown.clone(), shown.clone(), shown.clone());
    let text = move || {
        read.diagram(|diagram| diagram.edges.get(place).map(|edge| edge.note.clone()))
            .unwrap_or_default()
    };
    let start = node_ref();
    let area = bind_target(
        text_area()
            .label("说明")
            .placeholder("可选")
            .value(text)
            .bind(move |area| {
                area.auto_grow = Some((2, 8));
                area.read_only = !state.can_edit();
            })
            .on(move |text: &TextChanged| {
                let text = text.value.to_string();
                typed.edit_diagram(|diagram| {
                    if let Some(edge) = diagram.edges.get_mut(place) {
                        edge.note = text;
                    }
                });
            }),
        target_ids::DIAGRAM_EDGE_NOTE,
    );
    let ends = widget(row(8.0)).children((
        build_end(shown, editing, place, End::From, start),
        widget(Text::new("→").color(SemanticColorRole::Muted)),
        build_end(shown, editing, place, End::To, node_ref()),
    ));
    opened_field(
        editor_box(),
        start,
        (
            field("起点和终点", ends),
            field("说明", area),
            done(editing),
        ),
    )
}
