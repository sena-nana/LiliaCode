//! What a user does with the parts of a diagram before they are saved.

use std::collections::BTreeSet;

use lilia_contracts::{Diagram, DiagramEdge, DiagramNode};
use lilia_product::{
    DIAGRAM_MAX_CHARS, DIAGRAM_MAX_EDGES, DIAGRAM_MAX_NODES, DIAGRAM_NODE_NAME_MAX_CHARS,
    diagram_chars, edge_name,
};

/// How many parts a text names at most.
const MAX_NAMED: usize = 5;
const NAMED_CHARS: usize = 20;

/// A node or an edge of a diagram.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum DiagramPart {
    Node(String),
    Edge { from: String, to: String },
}

impl DiagramPart {
    pub fn of_edge(edge: &DiagramEdge) -> Self {
        Self::Edge {
            from: edge.from.clone(),
            to: edge.to.clone(),
        }
    }

    pub fn is_edge(&self, edge: &DiagramEdge) -> bool {
        matches!(self, Self::Edge { from, to } if (from, to) == (&edge.from, &edge.to))
    }

    pub fn is_in(&self, diagram: &Diagram) -> bool {
        match self {
            Self::Node(id) => diagram.node(id).is_some(),
            Self::Edge { .. } => diagram.edges.iter().any(|edge| self.is_edge(edge)),
        }
    }
}

/// What the user has to change before the diagram can be saved.
pub fn diagram_problem(diagram: &Diagram) -> Option<String> {
    let mut names = BTreeSet::new();
    for node in &diagram.nodes {
        let name = lilia_product::visible_line(&node.name);
        if name.is_empty() {
            return Some("有节点还没有名称".into());
        }
        if name.chars().count() > DIAGRAM_NODE_NAME_MAX_CHARS {
            let start = lilia_product::visible_excerpt(&name, NAMED_CHARS);
            return Some(format!("节点“{start}”的名称太长，请缩短"));
        }
        if names.contains(&name) {
            return Some(format!("有两个节点叫“{name}”"));
        }
        names.insert(name);
    }
    let is_open = |edge: &DiagramEdge| edge.from.is_empty() || edge.to.is_empty();
    if diagram.edges.iter().any(is_open) {
        return Some("有连线还没有选好起点和终点".into());
    }
    let problem = if diagram.nodes.len() > DIAGRAM_MAX_NODES {
        "节点太多，请删除一些"
    } else if diagram.edges.len() > DIAGRAM_MAX_EDGES {
        "连线太多，请删除一些"
    } else if diagram_chars(diagram) > DIAGRAM_MAX_CHARS {
        "内容太长，请缩短"
    } else {
        return None;
    };
    Some(problem.into())
}

/// Adds a node without a name, or finds the one that is there.
pub fn add_node(diagram: &mut Diagram) -> DiagramPart {
    let nameless = diagram
        .nodes
        .iter()
        .find(|node| node.name.trim().is_empty());
    if let Some(node) = nameless {
        return DiagramPart::Node(node.id.clone());
    }
    let id = uuid::Uuid::new_v4().simple().to_string()[..12].to_owned();
    diagram.nodes.push(DiagramNode {
        id: id.clone(),
        ..DiagramNode::default()
    });
    DiagramPart::Node(id)
}

/// Adds an edge without ends, or finds the one that still lacks one.
pub fn add_edge(diagram: &mut Diagram) -> DiagramPart {
    let open = |edge: &&DiagramEdge| edge.from.is_empty() || edge.to.is_empty();
    if let Some(edge) = diagram.edges.iter().find(open) {
        return DiagramPart::of_edge(edge);
    }
    let edge = DiagramEdge::default();
    let part = DiagramPart::of_edge(&edge);
    diagram.edges.push(edge);
    part
}

/// The edges of a node go with it.
pub fn remove_part(diagram: &mut Diagram, part: &DiagramPart) {
    match part {
        DiagramPart::Node(id) => {
            diagram.nodes.retain(|node| &node.id != id);
            diagram.edges.retain(|edge| !edge.touches(id));
        }
        DiagramPart::Edge { .. } => diagram.edges.retain(|edge| !part.is_edge(edge)),
    }
}

/// What the user changed between `seen` and `own`, on top of what others made of `seen`.
pub fn merged_diagram(seen: &Diagram, own: &Diagram, theirs: &Diagram) -> Diagram {
    let text = |seen: &String, own: &String, theirs: &String| {
        if own == seen { theirs } else { own }.clone()
    };
    let nodes = merged_parts(
        (&seen.nodes, &own.nodes, &theirs.nodes),
        |one, other| one.id == other.id,
        |seen, own, theirs| DiagramNode {
            id: theirs.id.clone(),
            name: text(&seen.name, &own.name, &theirs.name),
            note: text(&seen.note, &own.note, &theirs.note),
            path: text(&seen.path, &own.path, &theirs.path),
        },
    );
    let edges = merged_parts(
        (&seen.edges, &own.edges, &theirs.edges),
        DiagramEdge::joins,
        |seen, own, theirs| DiagramEdge {
            note: text(&seen.note, &own.note, &theirs.note),
            ..theirs.clone()
        },
    );
    let mut merged = Diagram {
        title: text(&seen.title, &own.title, &theirs.title),
        note: text(&seen.note, &own.note, &theirs.note),
        nodes,
        edges: Vec::new(),
        commit: theirs.commit.clone(),
    };
    for edge in edges {
        let missing: Vec<&String> = [&edge.from, &edge.to]
            .into_iter()
            .filter(|id| !id.is_empty() && merged.node(id).is_none())
            .collect();
        // The user's own edges bring back a node that others deleted.
        let is_own = own.edges.contains(&edge) && !seen.edges.contains(&edge);
        let back = missing.iter().filter_map(|id| own.node(id).cloned());
        let back: Vec<DiagramNode> = back.collect();
        if missing.is_empty() || is_own && back.len() == missing.len() {
            for node in back {
                if merged.node(&node.id).is_none() {
                    merged.nodes.push(node);
                }
            }
            merged.edges.push(edge);
        }
    }
    merged
}

/// What others added or changed since `seen` and what is not in `merged`, because the user removed it
/// or a node it joins.
pub fn parts_left_out(seen: &Diagram, merged: &Diagram, theirs: &Diagram) -> Vec<DiagramPart> {
    let nodes = theirs
        .nodes
        .iter()
        .filter(|node| !seen.nodes.contains(node));
    let edges = theirs
        .edges
        .iter()
        .filter(|edge| !seen.edges.contains(edge));
    let nodes = nodes.map(|node| DiagramPart::Node(node.id.clone()));
    let parts = nodes.chain(edges.map(DiagramPart::of_edge));
    parts.filter(|part| !part.is_in(merged)).collect()
}

/// The first of `parts` by the names they have in `diagram`, and how many more there are.
pub fn name_parts(diagram: &Diagram, parts: &[DiagramPart]) -> String {
    let names = parts.iter().take(MAX_NAMED).filter_map(|part| match part {
        DiagramPart::Node(id) => Some(format!("节点“{}”", diagram.node(id)?.name)),
        DiagramPart::Edge { .. } => {
            let edge = diagram.edges.iter().find(|edge| part.is_edge(edge))?;
            Some(format!("连线“{}”", edge_name(diagram, edge)))
        }
    });
    let names = names.collect::<Vec<_>>().join("、");
    match parts.len().saturating_sub(MAX_NAMED) {
        0 => names,
        more => format!("{names}，还有 {more} 处"),
    }
}

/// What the user removed stays away, as does what others removed and the user did not change.
fn merged_parts<T: Clone + PartialEq>(
    (seen, own, theirs): (&[T], &[T], &[T]),
    is_same: impl Fn(&T, &T) -> bool,
    merge: impl Fn(&T, &T, &T) -> T,
) -> Vec<T> {
    let find = |parts: &[T], one: &T| parts.iter().find(|part| is_same(part, one)).cloned();
    let mut merged: Vec<T> = theirs
        .iter()
        .filter_map(|part| match (find(seen, part), find(own, part)) {
            (Some(seen), Some(own)) => Some(merge(&seen, &own, part)),
            // Added by both. The user's own words count.
            (None, Some(own)) => Some(own),
            (Some(_), None) => None,
            (None, None) => Some(part.clone()),
        })
        .collect();
    let kept = own
        .iter()
        .filter(|part| find(theirs, part).is_none() && find(seen, part).as_ref() != Some(*part));
    merged.extend(kept.cloned());
    merged
}
