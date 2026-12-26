//! What a diagram may hold, and how two of them differ.

use std::collections::HashSet;

use lilia_contracts::{Diagram, DiagramEdge, DiagramNode};

use crate::asset::checked_title;
use crate::task::invalid;
use crate::{AssetField, AssetFieldChange, CommandError, visible_block, visible_line};

pub const DIAGRAM_MAX_NODES: usize = 100;
pub const DIAGRAM_MAX_EDGES: usize = 200;
pub const DIAGRAM_NODE_ID_MAX_CHARS: usize = 64;
pub const DIAGRAM_NODE_NAME_MAX_CHARS: usize = 100;
/// Of all texts but the title together.
pub const DIAGRAM_MAX_CHARS: usize = 6_000;

/// What counts towards [`DIAGRAM_MAX_CHARS`].
pub fn diagram_chars(diagram: &Diagram) -> usize {
    let nodes = diagram.nodes.iter();
    let nodes = nodes.flat_map(|node| [&node.name, &node.note, &node.path]);
    let edges = diagram.edges.iter().map(|edge| &edge.note);
    nodes
        .chain(edges)
        .chain([&diagram.note])
        .map(|text| text.trim().chars().count())
        .sum()
}

/// What a user would write to have an agent draw a diagram, or check the one called `title`. It is
/// put into the composer for them to edit and send.
pub fn diagram_prompt(title: Option<&str>) -> String {
    match title {
        Some(title) => format!(
            "对照现在的代码检查架构图“{}”，把已经变化的节点和连线更新到这张图里。",
            visible_line(title)
        ),
        None => {
            "读这个项目的代码，画一张架构图：有哪些主要部分，各自做什么，它们怎样连接。画好后保存\
                 到项目的设计页。"
                .to_owned()
        }
    }
}

/// An edge as a person reads it.
pub fn edge_name(diagram: &Diagram, edge: &DiagramEdge) -> String {
    let name = |id: &str| diagram.node(id).map_or(id, |node| &node.name).to_owned();
    format!("{} → {}", name(&edge.from), name(&edge.to))
}

pub(crate) fn changes(before: &Diagram, after: &Diagram) -> Vec<AssetFieldChange> {
    let text = |field, before: &str, after: &str| {
        (before != after).then(|| AssetFieldChange {
            field,
            before: before.to_owned(),
            after: after.to_owned(),
        })
    };
    let nodes = parts(
        &before.nodes,
        &after.nodes,
        |one, other| one.id == other.id,
        |(_, node)| node_text(node),
        (before, after),
        AssetField::Node,
    );
    let edges = parts(
        &before.edges,
        &after.edges,
        DiagramEdge::joins,
        |(diagram, edge)| with_note(edge_name(diagram, edge), &edge.note),
        (before, after),
        AssetField::Edge,
    );
    text(AssetField::Title, &before.title, &after.title)
        .into_iter()
        .chain(nodes)
        .chain(edges)
        .chain(text(AssetField::Note, &before.note, &after.note))
        .collect()
}

/// What was changed or taken away in the old order, then what is new.
fn parts<T: PartialEq>(
    before: &[T],
    after: &[T],
    is_same: impl Fn(&T, &T) -> bool,
    text: impl Fn((&Diagram, &T)) -> String,
    (old, new): (&Diagram, &Diagram),
    field: AssetField,
) -> Vec<AssetFieldChange> {
    let find = |parts: &'_ [T], one: &T| parts.iter().position(|other| is_same(one, other));
    let kept = before.iter().filter_map(|one| {
        let now = find(after, one).map(|index| &after[index]);
        (now != Some(one)).then(|| AssetFieldChange {
            field,
            before: text((old, one)),
            after: now.map(|now| text((new, now))).unwrap_or_default(),
        })
    });
    let added = after.iter().filter(|one| find(before, one).is_none());
    let added = added.map(|one| AssetFieldChange {
        field,
        before: String::new(),
        after: text((new, one)),
    });
    kept.chain(added).collect()
}

fn node_text(node: &DiagramNode) -> String {
    let name = if node.path.is_empty() {
        node.name.clone()
    } else {
        format!("{} · {}", node.name, node.path)
    };
    with_note(name, &node.note)
}

fn with_note(name: String, note: &str) -> String {
    if note.is_empty() {
        name
    } else {
        format!("{name}\n{note}")
    }
}

/// `diagram` as it is stored, if it keeps to the limits.
pub(crate) fn checked(diagram: &Diagram) -> Result<Diagram, CommandError> {
    let is_commit = |commit: &&String| {
        (7..=64).contains(&commit.len()) && commit.bytes().all(|byte| byte.is_ascii_hexdigit())
    };
    let nodes = diagram.nodes.iter().map(|node| DiagramNode {
        id: node.id.trim().to_owned(),
        name: visible_line(&node.name),
        note: visible_block(&node.note),
        path: visible_line(&node.path),
    });
    let edges = diagram.edges.iter().map(|edge| DiagramEdge {
        from: edge.from.trim().to_owned(),
        to: edge.to.trim().to_owned(),
        note: visible_block(&edge.note),
    });
    let diagram = Diagram {
        title: checked_title(&diagram.title)?,
        note: visible_block(&diagram.note),
        nodes: nodes.collect(),
        edges: edges.collect(),
        commit: diagram.commit.as_ref().filter(is_commit).cloned(),
    };

    let at_most = |field: &str, count: usize, limit: usize| {
        if count > limit {
            return Err(invalid(field, &format!("a diagram has at most {limit}")));
        }
        Ok(())
    };
    if diagram.nodes.is_empty() {
        return Err(invalid("nodes", "a diagram must show something"));
    }
    at_most("nodes", diagram.nodes.len(), DIAGRAM_MAX_NODES)?;
    at_most("edges", diagram.edges.len(), DIAGRAM_MAX_EDGES)?;
    at_most("content", diagram_chars(&diagram), DIAGRAM_MAX_CHARS)?;

    let (mut ids, mut names) = (HashSet::new(), HashSet::new());
    for DiagramNode { id, name, .. } in &diagram.nodes {
        for (text, limit) in [
            (id, DIAGRAM_NODE_ID_MAX_CHARS),
            (name, DIAGRAM_NODE_NAME_MAX_CHARS),
        ] {
            if text.is_empty() || text.chars().count() > limit {
                let message = "a node needs an id and a name of at most";
                let message = format!(
                    "{message} {DIAGRAM_NODE_ID_MAX_CHARS} and {DIAGRAM_NODE_NAME_MAX_CHARS} \
                     characters"
                );
                return Err(invalid("nodes", &message));
            }
        }
        if !ids.insert(id) {
            return Err(invalid("nodes", &format!("two nodes have the id `{id}`")));
        }
        if !names.insert(name) {
            return Err(invalid("nodes", &format!("two nodes are named `{name}`")));
        }
    }
    let mut joined = HashSet::new();
    for DiagramEdge { from, to, .. } in &diagram.edges {
        if let Some(missing) = [from, to].into_iter().find(|id| !ids.contains(id)) {
            let message = format!("an edge names the node `{missing}`, which is not there");
            return Err(invalid("edges", &message));
        }
        if !joined.insert((from, to)) {
            let message = format!("there are two edges from `{from}` to `{to}`; join their notes");
            return Err(invalid("edges", &message));
        }
    }
    Ok(diagram)
}
