//! The picture of a diagram, laid out by itself and only to look at.

use lilia_contracts::Diagram;
use nana_ui::icons_tabler as tabler;
use nana_ui::runtime::diagram::typed::{Direction, StateDiagram, StateNode, StateTransition};
use nana_ui::runtime::diagram::{
    DiagramMetrics, Emphasis, FixedMeasure, Item, Limits, layout, layout_with,
};
use nana_ui::runtime::view::{
    AnyView, EntityRef, IntoView, Store, StorePath, button, computed, entity_ref, on_mount, signal,
    untrack, when, widget,
};
use nana_ui::runtime::{
    Activate, AlignSpec, AppContext, DiagramView, Dialog, DialogToggled, IconButton, LengthSpec,
    ScrollAxes, ScrollOffset, ScrollView, SemanticColorRole, SizeChanged, Stack, Text,
};
use nana_ui::theme::{HAIRLINE, RadiusTier};
use nana_ui::{ButtonKind, DialogSize};

use super::milestone_dialogs::buttons;
use super::parts::column;
use crate::store::{
    AssetsStoreStoreFields, DiagramPart, ProjectPageStoreStoreFields, WorkbenchStore,
    WorkbenchStoreStoreFields, edited_diagram,
};
use crate::target_ids::{self, bind_target};

/// What there is for the picture in the detail.
const WIDTH_PX: f32 = 300.0;
const MAX_HEIGHT_PX: f32 = 280.0;
/// Text that is smaller than this is hard to read.
const LEGIBLE_SCALE: f32 = 0.6;
const ENLARGED_MAX_HEIGHT_PX: f32 = 620.0;
const NAMELESS: &str = "没有名称";

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Picture {
    /// There is no node yet.
    Nothing,
    Failed,
    Drawn {
        diagram: StateDiagram,
        /// The width and height without scaling.
        size: [f32; 2],
    },
}

impl Picture {
    pub fn of(diagram: &Diagram) -> Self {
        if diagram.nodes.is_empty() {
            return Self::Nothing;
        }
        let [wide, high] = [Direction::LR, Direction::TB].map(|direction| draw(diagram, direction));
        let scale = |drawn: &(StateDiagram, [f32; 2])| fit(drawn.1);
        let drawn = match (wide, high) {
            (Some(wide), Some(high)) => {
                let keeps = scale(&wide) >= LEGIBLE_SCALE || scale(&wide) >= scale(&high);
                Some(if keeps { wide } else { high })
            }
            (wide, high) => wide.or(high),
        };
        match drawn {
            Some((diagram, size)) => Self::Drawn { diagram, size },
            None => Self::Failed,
        }
    }
}

/// How much a picture is scaled down in the detail.
fn fit([width, height]: [f32; 2]) -> f32 {
    (WIDTH_PX / width).min(MAX_HEIGHT_PX / height).min(1.0)
}

/// The length keeps apart ids that hold what stands between them.
fn edge_id(from: &str, to: &str) -> String {
    format!("{}:{from}>{to}", from.len())
}

/// `None` if it cannot be laid out, for example because it gets too large.
fn draw(diagram: &Diagram, direction: Direction) -> Option<(StateDiagram, [f32; 2])> {
    let nodes = diagram.nodes.iter().map(|node| {
        let name = lilia_product::visible_line(&node.name);
        let name = if name.is_empty() {
            NAMELESS.into()
        } else {
            name
        };
        StateNode::new(&node.id).label(name)
    });
    let drawn = nodes.fold(StateDiagram::new(direction), StateDiagram::state);
    let edges = diagram
        .edges
        .iter()
        .filter(|edge| diagram.node(&edge.from).is_some() && diagram.node(&edge.to).is_some())
        .map(|edge| StateTransition::new(&edge.from, &edge.to).id(edge_id(&edge.from, &edge.to)));
    let drawn = edges.fold(drawn, StateDiagram::transition);
    // The view measures the real text, which can take a little more room than this.
    let limits = Limits {
        canvas: Limits::DEFAULT.canvas * 0.8,
        ..Limits::DEFAULT
    };
    let parsed = drawn.build(&limits).ok()?;
    let scene = layout(&parsed, &FixedMeasure, &DiagramMetrics::DEFAULT, &limits).ok()?;
    Some((drawn, scene.size))
}

/// Where the middle of a node is, as parts of the whole width and height.
fn middle_of(diagram: &StateDiagram, node: &str) -> Option<[f32; 2]> {
    let limits = Limits::DEFAULT;
    let parsed = diagram.build(&limits).ok()?;
    let place = |emphasis: &Emphasis| {
        let metrics = DiagramMetrics::DEFAULT;
        layout_with(&parsed, &FixedMeasure, &metrics, &limits, emphasis).ok()
    };
    // The scene does not name its shapes. Only the colours of the node differ between the two.
    let (plain, emphasized) = (place(&Emphasis::NONE)?, place(&Emphasis::new().node(node))?);
    let plain_size = plain.size;
    let mut items = plain.items.iter().zip(&emphasized.items);
    items.find_map(|(plain, emphasized)| match emphasized {
        Item::Shape { geom, .. } if plain != emphasized => {
            let [x, y] = geom.bounds().center();
            Some([x / plain_size[0], y / plain_size[1]])
        }
        _ => None,
    })
}

fn labelled(diagram: &StateDiagram) -> Option<DiagramView> {
    let view = DiagramView::state(diagram.clone()).ok()?;
    Some(view.label("架构图"))
}

fn view(diagram: &StateDiagram, part: Option<&DiagramPart>, width: LengthSpec) -> Option<AnyView> {
    let emphasis = match part {
        None => Emphasis::NONE,
        Some(DiagramPart::Node(id)) => Emphasis::new().node(id),
        Some(DiagramPart::Edge { from, to }) => Emphasis::new().edge(edge_id(from, to)),
    };
    let view = labelled(diagram)?.emphasis(emphasis);
    let bounds = Stack::column(0.0)
        .align(AlignSpec::Center)
        .shrink(0.0)
        .with_layout(|layout| {
            layout.width = Some(width);
            layout.max_width = Some(LengthSpec::Percent(100.0));
        });
    Some(widget(bounds).children(widget(view)).into_any())
}

/// In the detail. `part` is what the user edits.
pub(super) fn build_picture(picture: &Picture, part: Option<&DiagramPart>) -> AnyView {
    let content = match picture {
        Picture::Nothing => return ().into_any(),
        Picture::Failed => None,
        Picture::Drawn { diagram, size } => {
            let width = LengthSpec::Px((size[0] * (MAX_HEIGHT_PX / size[1]).min(1.0)).ceil());
            view(diagram, part, width)
        }
    };
    let content = content.unwrap_or_else(|| {
        widget(Text::new("这张图没有显示成功").color(SemanticColorRole::Muted)).into_any()
    });
    widget(
        column(0.0)
            .align(AlignSpec::Center)
            .border(SemanticColorRole::BorderSoft, HAIRLINE)
            .radius(RadiusTier::Lg)
            .padding(16.0),
    )
    .children(content)
    .into_any()
}

/// Scrolls so that `node` is in the middle, as far as the picture reaches.
fn show_first(
    cx: &mut AppContext,
    scroll: EntityRef<ScrollView>,
    picture: Option<Picture>,
    node: Option<String>,
) {
    let (Some(Picture::Drawn { diagram, .. }), Some(node)) = (picture, node) else {
        return;
    };
    let (Some([x, y]), Some(scroll)) = (middle_of(&diagram, &node), scroll.get()) else {
        return;
    };
    let Some(metrics) = cx.world().scroll_metrics(scroll.stable_id()) else {
        return;
    };
    let offset =
        |middle: f32, content: f32, viewport: f32| (middle * content - viewport / 2.0).max(0.0);
    let offset = ScrollOffset {
        x: offset(x, metrics.content_width, metrics.viewport_width),
        y: offset(y, metrics.content_height, metrics.viewport_height),
    };
    let _ = cx.restore_scroll_offset(scroll, offset);
}

/// The picture of the selected diagram in its full size.
pub fn build_enlarged_diagram(
    store: Store<WorkbenchStore>,
    dialog_ref: EntityRef<Dialog>,
) -> impl IntoView {
    let assets = store.project_page().assets();
    let shown = computed(move || {
        let open = assets.enlarged().get().is_some();
        let diagram = open.then(|| edited_diagram(store, &assets.selected().get()));
        diagram.flatten()
    });
    let picture = computed(move || shown.with(|diagram| diagram.as_ref().map(Picture::of)));
    let scroll = entity_ref::<ScrollView>();
    let drawn = move |read: &mut dyn FnMut(&StateDiagram, [f32; 2])| {
        picture.with(|picture| {
            if let Some(Picture::Drawn { diagram, size }) = picture {
                read(diagram, *size);
            }
        });
    };
    let is_drawn = move || picture.with(|picture| matches!(picture, Some(Picture::Drawn { .. })));
    // Stays when the diagram changes, so that the user keeps their place.
    let content = when(is_drawn, move || {
        // It is put in place once, when it is opened.
        let placed = signal(false);
        let place = when(
            move || placed.get(),
            move || {
                on_mount(move |cx: &mut AppContext| {
                    let picture = untrack(|| picture.get());
                    show_first(cx, scroll, picture, assets.enlarged().get_untracked());
                });
            },
        );
        let bounds = widget(Stack::column(0.0))
            .bind(move |bounds| {
                drawn(&mut |_, size| {
                    *bounds = Stack::column(0.0).shrink(0.0).with_layout(|layout| {
                        layout.width = Some(LengthSpec::Px(size[0].ceil()));
                    });
                });
            })
            .on(move |_: &SizeChanged| {
                if !placed.get_untracked() {
                    placed.set(true);
                }
            });
        let view = untrack(|| {
            let mut view = None;
            drawn(&mut |diagram, _| view = labelled(diagram));
            view
        });
        let view = view.map(|view| {
            widget(view).bind(move |view| {
                drawn(&mut |diagram, _| {
                    if let Some(changed) = labelled(diagram) {
                        *view = changed;
                    }
                });
            })
        });
        (bounds.children(view), place)
    });
    let body = widget(
        ScrollView::new(ScrollAxes::Both)
            .label("架构图")
            .with_layout(|layout| {
                layout.width = Some(LengthSpec::Fill);
                layout.min_width = Some(LengthSpec::Px(0.0));
                layout.max_height = Some(LengthSpec::Px(ENLARGED_MAX_HEIGHT_PX));
            }),
    )
    .entity_ref(scroll)
    .children(content);
    let close = move || assets.enlarged().set(None);
    bind_target(
        widget(Dialog::new("架构图").size(DialogSize::Wide))
            .entity_ref(dialog_ref)
            .bind(move |dialog| {
                let title = shown.with(|shown| shown.as_ref().map(|shown| shown.title.clone()));
                let title = title.filter(|title| !title.trim().is_empty());
                dialog.title = title.unwrap_or_else(|| String::from("架构图")).into();
            })
            .open(is_drawn)
            .body(body)
            .close_action(
                widget(IconButton::tool(tabler::X, "关闭")).on(move |_: &Activate| close()),
            )
            .footer(buttons(
                button("关闭")
                    .kind(ButtonKind::Primary)
                    .on(move |_: &Activate| close()),
            ))
            .on(move |toggled: &DialogToggled| {
                if !toggled.open && assets.enlarged().get_untracked().is_some() {
                    close();
                }
            }),
        target_ids::DIAGRAM_DIALOG,
    )
}

#[cfg(test)]
mod tests {
    use lilia_contracts::{DiagramEdge, DiagramNode};
    use lilia_product::DIAGRAM_MAX_NODES;

    use super::*;

    fn diagram(nodes: usize, edges: impl Iterator<Item = (usize, usize)>) -> Diagram {
        let node = |at: usize| DiagramNode {
            id: at.to_string(),
            name: format!("负责第 {at} 件事而且名称很长的一个部分"),
            ..DiagramNode::default()
        };
        let edge = |(from, to): (usize, usize)| DiagramEdge {
            from: from.to_string(),
            to: to.to_string(),
            note: String::new(),
        };
        Diagram {
            nodes: (0..nodes).map(node).collect(),
            edges: edges.map(edge).collect(),
            ..Diagram::default()
        }
    }

    #[test]
    fn long_and_loose_diagrams_are_drawn() {
        let full = DIAGRAM_MAX_NODES;
        let chain = (1..full).map(|at| (at - 1, at));
        let round = (0..full).map(|at| (at, (at + 1) % full));
        for diagram in [
            diagram(1, std::iter::once((0, 0))),
            diagram(full, std::iter::empty()),
            diagram(full, chain),
            diagram(full, round),
        ] {
            assert!(matches!(Picture::of(&diagram), Picture::Drawn { .. }));
        }
    }

    #[test]
    fn ids_never_mix_up_two_edges() {
        let mut odd = diagram(4, [(0, 1), (2, 3)].into_iter());
        let ids = ["a>b", "c", "a", "b>c"];
        for (node, id) in odd.nodes.iter_mut().zip(ids) {
            node.id = id.into();
        }
        for (edge, (from, to)) in odd.edges.iter_mut().zip([("a>b", "c"), ("a", "b>c")]) {
            (edge.from, edge.to) = (from.into(), to.into());
        }
        assert!(matches!(Picture::of(&odd), Picture::Drawn { .. }));
    }

    #[test]
    fn a_picture_that_gets_too_large_is_told_apart() {
        let full = DIAGRAM_MAX_NODES;
        let mut long = diagram(full, (1..full).map(|at| (at - 1, at)));
        for node in &mut long.nodes {
            node.name = node.name.repeat(3);
        }
        assert!(Picture::of(&long) == Picture::Failed);
        assert_eq!(
            Picture::of(&diagram(0, std::iter::empty())),
            Picture::Nothing
        );
    }
}
